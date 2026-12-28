//! Debounce and size-stability checking for files that may still be written,
//! driven by an injected clock and an injected size probe so it runs without
//! a real filesystem or real time.
//!
//! Timing is the Electron watcher's (`electron/watcher.js`): an event starts
//! a debounce of `policy.debounce`, restarted by every further event for the
//! same path. When it expires the path is *checking*: it is probed every
//! `policy.poll_interval`; the first probe only records a size, and the file
//! is ready once `policy.stable_polls` further probes in a row return that
//! same size. With [`ELECTRON_POLICY`] an unchanging file is ready
//! 1500 + 4 * 500 = 3500 ms after its last event. The probe is never called
//! during the debounce.
//!
//! Where this deliberately differs from the Electron build:
//!
//! - An event for a path that is already checking restarts that path's
//!   debounce; it never starts a second, parallel check (the Electron build
//!   runs both and reports the file twice).
//! - A probe error other than `NotFound` (a file locked while it is written:
//!   `EBUSY`, a sharing violation, `PermissionDenied`) counts as "not stable
//!   yet": the recorded size is discarded, so the next readable probe is a
//!   new first probe, and probing goes on. After
//!   `policy.max_unreadable_polls` such errors in a row the path is dropped
//!   with [`Stability::Unreadable`]. (The Electron build drops the file at the
//!   first error of any kind.)

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Monotonic time, as a duration since an arbitrary fixed origin.
pub trait Clock: Send + Sync {
    fn now(&self) -> Duration;
}

/// Reads the current size of a file. `Err` with `NotFound` means the file is
/// gone; any other error means it could not be read right now.
pub trait SizeProbe: Send + Sync {
    fn size(&self, path: &Path) -> io::Result<u64>;
}

/// Debounce and polling parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StabilityPolicy {
    /// Quiet time after the last event before checking starts.
    pub debounce: Duration,
    /// Time between size probes while checking.
    pub poll_interval: Duration,
    /// Equal sizes in a row, after the first probe, that make a file ready.
    pub stable_polls: u32,
    /// Unreadable probes in a row after which a path is dropped.
    pub max_unreadable_polls: u32,
}

/// The Electron build's timing (`DEBOUNCE_MS`, `STABLE_INTERVAL_MS`,
/// `STABLE_POLLS` in `electron/watcher.js`), with a one-minute allowance for
/// a file that stays locked.
pub const ELECTRON_POLICY: StabilityPolicy = StabilityPolicy {
    debounce: Duration::from_millis(1500),
    poll_interval: Duration::from_millis(500),
    stable_polls: 3,
    max_unreadable_polls: 120,
};

/// What a finished check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stability {
    /// The size held: report the file. `initial` is the flag of the latest
    /// event noted for the path.
    Ready { path: PathBuf, initial: bool },
    /// The probe answered `NotFound`: the file went away before it was stable.
    Gone { path: PathBuf },
    /// The probe failed `max_unreadable_polls` times in a row with an error
    /// other than `NotFound`; `kind` is the last error's kind.
    Unreadable { path: PathBuf, kind: io::ErrorKind },
}

/// Tracks every path between its last event and its outcome. One tracker per
/// watcher.
pub struct StabilityTracker {
    policy: StabilityPolicy,
    clock: Arc<dyn Clock>,
    probe: Arc<dyn SizeProbe>,
    entries: HashMap<PathBuf, Entry>,
    /// Every tracked path keyed by its next step: (due time, note order).
    schedule: BTreeMap<(Duration, u64), PathBuf>,
    next_seq: u64,
    debouncing: usize,
    checking: usize,
    last_started: Option<String>,
}

struct Entry {
    key: (Duration, u64),
    initial: bool,
    phase: Phase,
}

enum Phase {
    Debouncing,
    Checking { last_size: Option<u64>, equal_polls: u32, unreadable_polls: u32 },
}

enum Step {
    Continue,
    Done(Stability),
}

impl StabilityTracker {
    pub fn new(policy: StabilityPolicy, clock: Arc<dyn Clock>, probe: Arc<dyn SizeProbe>) -> StabilityTracker {
        StabilityTracker {
            policy,
            clock,
            probe,
            entries: HashMap::new(),
            schedule: BTreeMap::new(),
            next_seq: 0,
            debouncing: 0,
            checking: 0,
            last_started: None,
        }
    }

    /// Notes an fs event for `path` at `clock.now()`: starts its debounce, or
    /// restarts it when the path is already debouncing or checking (a
    /// checking path goes back to debouncing and its size history is
    /// discarded). The `initial` flag of the latest event wins.
    pub fn note_event(&mut self, path: PathBuf, initial: bool) {
        self.forget(&path);
        let key = (self.clock.now() + self.policy.debounce, self.next_seq);
        self.next_seq += 1;
        self.schedule.insert(key, path.clone());
        self.entries.insert(path, Entry { key, initial, phase: Phase::Debouncing });
        self.debouncing += 1;
    }

    /// Stops tracking `path` without an outcome. Returns whether it was
    /// tracked.
    pub fn forget(&mut self, path: &Path) -> bool {
        match self.entries.remove(path) {
            Some(entry) => {
                self.schedule.remove(&entry.key);
                self.uncount(&entry.phase);
                true
            }
            None => false,
        }
    }

    /// Stops tracking every path at or under `dir`. Returns how many were
    /// tracked.
    pub fn forget_under(&mut self, dir: &Path) -> usize {
        let doomed: Vec<PathBuf> = self.entries.keys().filter(|path| path.starts_with(dir)).cloned().collect();
        for path in &doomed {
            self.forget(path);
        }
        doomed.len()
    }

    /// Stops tracking everything.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.schedule.clear();
        self.debouncing = 0;
        self.checking = 0;
        self.last_started = None;
    }

    /// Runs every step that is due at `clock.now()` (debounces expiring,
    /// probes falling due), in deadline order, ties in the order the paths
    /// were noted, probing once per due probe even when the clock jumped past
    /// several. Returns the outcomes reached, in that order.
    pub fn poll(&mut self) -> Vec<Stability> {
        let now = self.clock.now();
        let mut outcomes = Vec::new();
        while let Some((&key, _)) = self.schedule.first_key_value() {
            if key.0 > now {
                break;
            }
            let path = self.schedule.remove(&key).expect("scheduled key is present");
            match self.step(&path, key) {
                Step::Continue => {}
                Step::Done(outcome) => outcomes.push(outcome),
            }
        }
        outcomes
    }

    /// Runs the step due at `key` for `path`, rescheduling it when the check
    /// goes on.
    fn step(&mut self, path: &Path, key: (Duration, u64)) -> Step {
        let poll_interval = self.policy.poll_interval;
        let next_key = (key.0 + poll_interval, key.1);
        let entry = self.entries.get_mut(path).expect("scheduled path is tracked");
        match &mut entry.phase {
            Phase::Debouncing => {
                entry.phase = Phase::Checking { last_size: None, equal_polls: 0, unreadable_polls: 0 };
                entry.key = next_key;
                self.debouncing -= 1;
                self.checking += 1;
                self.last_started = path.file_name().map(|name| name.to_string_lossy().into_owned());
                self.schedule.insert(next_key, path.to_path_buf());
                Step::Continue
            }
            Phase::Checking { last_size, equal_polls, unreadable_polls } => {
                let outcome = match self.probe.size(path) {
                    Ok(size) => {
                        *unreadable_polls = 0;
                        if *last_size == Some(size) {
                            *equal_polls += 1;
                        } else {
                            *last_size = Some(size);
                            *equal_polls = 0;
                        }
                        (*equal_polls >= self.policy.stable_polls)
                            .then(|| Stability::Ready { path: path.to_path_buf(), initial: entry.initial })
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        Some(Stability::Gone { path: path.to_path_buf() })
                    }
                    Err(error) => {
                        *last_size = None;
                        *equal_polls = 0;
                        *unreadable_polls += 1;
                        (*unreadable_polls >= self.policy.max_unreadable_polls)
                            .then(|| Stability::Unreadable { path: path.to_path_buf(), kind: error.kind() })
                    }
                };
                match outcome {
                    Some(outcome) => {
                        self.entries.remove(path);
                        self.checking -= 1;
                        if self.checking == 0 {
                            self.last_started = None;
                        }
                        Step::Done(outcome)
                    }
                    None => {
                        entry.key = next_key;
                        self.schedule.insert(next_key, path.to_path_buf());
                        Step::Continue
                    }
                }
            }
        }
    }

    fn uncount(&mut self, phase: &Phase) {
        match phase {
            Phase::Debouncing => self.debouncing -= 1,
            Phase::Checking { .. } => {
                self.checking -= 1;
                if self.checking == 0 {
                    self.last_started = None;
                }
            }
        }
    }

    /// The earliest moment a step is due, or `None` when nothing is tracked.
    pub fn next_deadline(&self) -> Option<Duration> {
        self.schedule.first_key_value().map(|(key, _)| key.0)
    }

    /// Paths waiting out their debounce.
    pub fn debouncing(&self) -> usize {
        self.debouncing
    }

    /// Paths being probed (the Electron build's `inFlight`).
    pub fn checking(&self) -> usize {
        self.checking
    }

    /// While any path is checking: the base name of the path whose check
    /// started most recently, kept even after that path finishes as long as
    /// another is still checking (the Electron build's `currentFile`).
    /// `None` when nothing is checking.
    pub fn current_file(&self) -> Option<String> {
        if self.checking == 0 {
            None
        } else {
            self.last_started.clone()
        }
    }

    /// Whether `path` is debouncing or checking.
    pub fn is_tracked(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }
}
