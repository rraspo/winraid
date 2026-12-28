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
    _private: (),
}

impl StabilityTracker {
    pub fn new(policy: StabilityPolicy, clock: Arc<dyn Clock>, probe: Arc<dyn SizeProbe>) -> StabilityTracker {
        let _ = (policy, clock, probe);
        unimplemented!()
    }

    /// Notes an fs event for `path` at `clock.now()`: starts its debounce, or
    /// restarts it when the path is already debouncing or checking (a
    /// checking path goes back to debouncing and its size history is
    /// discarded). The `initial` flag of the latest event wins.
    pub fn note_event(&mut self, path: PathBuf, initial: bool) {
        let _ = (path, initial);
        unimplemented!()
    }

    /// Stops tracking `path` without an outcome. Returns whether it was
    /// tracked.
    pub fn forget(&mut self, path: &Path) -> bool {
        let _ = path;
        unimplemented!()
    }

    /// Stops tracking every path at or under `dir`. Returns how many were
    /// tracked.
    pub fn forget_under(&mut self, dir: &Path) -> usize {
        let _ = dir;
        unimplemented!()
    }

    /// Stops tracking everything.
    pub fn clear(&mut self) {
        unimplemented!()
    }

    /// Runs every step that is due at `clock.now()` (debounces expiring,
    /// probes falling due), in deadline order, ties in the order the paths
    /// were noted, probing once per due probe even when the clock jumped past
    /// several. Returns the outcomes reached, in that order.
    pub fn poll(&mut self) -> Vec<Stability> {
        unimplemented!()
    }

    /// The earliest moment a step is due, or `None` when nothing is tracked.
    pub fn next_deadline(&self) -> Option<Duration> {
        unimplemented!()
    }

    /// Paths waiting out their debounce.
    pub fn debouncing(&self) -> usize {
        unimplemented!()
    }

    /// Paths being probed (the Electron build's `inFlight`).
    pub fn checking(&self) -> usize {
        unimplemented!()
    }

    /// While any path is checking: the base name of the path whose check
    /// started most recently, kept even after that path finishes as long as
    /// another is still checking (the Electron build's `currentFile`).
    /// `None` when nothing is checking.
    pub fn current_file(&self) -> Option<String> {
        unimplemented!()
    }

    /// Whether `path` is debouncing or checking.
    pub fn is_tracked(&self, path: &Path) -> bool {
        let _ = path;
        unimplemented!()
    }
}
