//! Fakes for the watcher tests: a manual clock, a scripted size probe, an
//! in-memory directory lister, a synthetic event source and a hub harness.
//! Nothing here touches the real filesystem.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use winraid_lib::watcher::{
    Clock, DirEntry, DirLister, EntryKind, EventSource, FsEvent, Hub, HubDeps, HubOutput, ScanResource,
    SizeProbe, WatcherHub, ELECTRON_POLICY,
};

pub const DEBOUNCE_MS: u64 = 1500;
pub const POLL_MS: u64 = 500;
/// An unchanging file is ready this long after its last event.
pub const READY_AFTER_MS: u64 = DEBOUNCE_MS + 4 * POLL_MS;

pub fn root() -> PathBuf {
    PathBuf::from(r"C:\Users\user\Videos")
}

pub fn music() -> PathBuf {
    PathBuf::from(r"C:\Users\user\Music")
}

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ManualClock {
    now: Mutex<Duration>,
}

impl ManualClock {
    pub fn set_ms(&self, ms: u64) {
        *self.now.lock().unwrap() = Duration::from_millis(ms);
    }
    pub fn set(&self, at: Duration) {
        *self.now.lock().unwrap() = at;
    }
    pub fn now_ms(&self) -> u64 {
        self.now.lock().unwrap().as_millis() as u64
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }
}

// ---------------------------------------------------------------------------
// Size probe
// ---------------------------------------------------------------------------

/// Sizes per path. A scripted sequence hands out one value per probe and the
/// last one sticks. An unknown path answers `NotFound`.
#[derive(Default)]
pub struct FakeProbe {
    sizes: Mutex<HashMap<PathBuf, VecDeque<Result<u64, io::ErrorKind>>>>,
    calls: Mutex<Vec<PathBuf>>,
}

impl FakeProbe {
    pub fn set(&self, path: &Path, size: u64) {
        self.script(path, vec![Ok(size)]);
    }
    pub fn script(&self, path: &Path, steps: Vec<Result<u64, io::ErrorKind>>) {
        self.sizes.lock().unwrap().insert(path.to_path_buf(), steps.into());
    }
    pub fn sizes(&self, path: &Path, sizes: &[u64]) {
        self.script(path, sizes.iter().map(|size| Ok(*size)).collect());
    }
    pub fn remove(&self, path: &Path) {
        self.sizes.lock().unwrap().remove(path);
    }
    pub fn calls(&self) -> Vec<PathBuf> {
        self.calls.lock().unwrap().clone()
    }
    pub fn calls_for(&self, path: &Path) -> usize {
        self.calls.lock().unwrap().iter().filter(|called| called.as_path() == path).count()
    }
    pub fn clear_calls(&self) {
        self.calls.lock().unwrap().clear();
    }
}

impl SizeProbe for FakeProbe {
    fn size(&self, path: &Path) -> io::Result<u64> {
        self.calls.lock().unwrap().push(path.to_path_buf());
        let mut sizes = self.sizes.lock().unwrap();
        let Some(steps) = sizes.get_mut(path) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        };
        let step = if steps.len() > 1 { steps.pop_front().unwrap() } else { *steps.front().unwrap() };
        step.map_err(|kind| io::Error::new(kind, "scripted error"))
    }
}

pub fn busy() -> io::ErrorKind {
    io::ErrorKind::ResourceBusy
}

// ---------------------------------------------------------------------------
// Directory lister
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeLister {
    dirs: Mutex<HashMap<PathBuf, Result<Vec<DirEntry>, io::ErrorKind>>>,
    calls: AtomicUsize,
}

impl FakeLister {
    pub fn set(&self, dir: &Path, entries: Vec<DirEntry>) {
        self.dirs.lock().unwrap().insert(dir.to_path_buf(), Ok(entries));
    }
    pub fn fail(&self, dir: &Path, kind: io::ErrorKind) {
        self.dirs.lock().unwrap().insert(dir.to_path_buf(), Err(kind));
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl DirLister for FakeLister {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntry>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.dirs.lock().unwrap().get(dir) {
            Some(Ok(entries)) => Ok(entries.clone()),
            Some(Err(kind)) => Err(io::Error::new(*kind, "scripted error")),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such folder")),
        }
    }
}

pub fn file(name: &str) -> DirEntry {
    DirEntry { name: name.to_string(), kind: EntryKind::File }
}
pub fn dir(name: &str) -> DirEntry {
    DirEntry { name: name.to_string(), kind: EntryKind::Dir }
}
pub fn other(name: &str) -> DirEntry {
    DirEntry { name: name.to_string(), kind: EntryKind::Other }
}

// ---------------------------------------------------------------------------
// Event source
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct SourceShared {
    queue: Mutex<VecDeque<FsEvent>>,
    opened: Mutex<Vec<PathBuf>>,
    closed: AtomicUsize,
    open_error: Mutex<Option<io::ErrorKind>>,
}

/// The test's handle on a source after the hub owns it.
#[derive(Clone, Default)]
pub struct SourceHandle(pub Arc<SourceShared>);

impl SourceHandle {
    pub fn push(&self, event: FsEvent) {
        self.0.queue.lock().unwrap().push_back(event);
    }
    pub fn opened(&self) -> Vec<PathBuf> {
        self.0.opened.lock().unwrap().clone()
    }
    pub fn closed(&self) -> usize {
        self.0.closed.load(Ordering::SeqCst)
    }
    pub fn fail_open(&self, kind: io::ErrorKind) {
        *self.0.open_error.lock().unwrap() = Some(kind);
    }
    pub fn source(&self) -> Box<dyn EventSource> {
        Box::new(SyntheticSource(self.0.clone()))
    }
}

pub struct SyntheticSource(Arc<SourceShared>);

impl EventSource for SyntheticSource {
    fn open(&mut self, root: &Path) -> io::Result<()> {
        self.0.opened.lock().unwrap().push(root.to_path_buf());
        match *self.0.open_error.lock().unwrap() {
            Some(kind) => Err(io::Error::new(kind, "scripted error")),
            None => Ok(()),
        }
    }
    fn drain(&mut self) -> Vec<FsEvent> {
        self.0.queue.lock().unwrap().drain(..).collect()
    }
    fn close(&mut self) {
        self.0.closed.fetch_add(1, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// Scan resource
// ---------------------------------------------------------------------------

pub struct CountingResource {
    pub closes: Arc<AtomicUsize>,
    pub fail: bool,
}

impl ScanResource for CountingResource {
    fn close(&mut self) -> Result<(), String> {
        self.closes.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("already closed".to_string())
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Hub harness
// ---------------------------------------------------------------------------

pub struct Harness {
    pub hub: Hub,
    pub clock: Arc<ManualClock>,
    pub probe: Arc<FakeProbe>,
    pub lister: Arc<FakeLister>,
    pub transferred: Arc<Mutex<HashSet<PathBuf>>>,
    pub predicate_calls: Arc<AtomicUsize>,
}

impl Harness {
    pub fn new() -> Harness {
        Harness::with_batch(1000)
    }

    pub fn with_batch(scan_batch: usize) -> Harness {
        let clock = Arc::new(ManualClock::default());
        let probe = Arc::new(FakeProbe::default());
        let lister = Arc::new(FakeLister::default());
        lister.set(&root(), vec![]);
        lister.set(&music(), vec![]);
        let transferred: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        let predicate_calls = Arc::new(AtomicUsize::new(0));
        let seen = transferred.clone();
        let counter = predicate_calls.clone();
        let hub = Hub::new(HubDeps {
            clock: clock.clone(),
            probe: probe.clone(),
            lister: lister.clone(),
            already_transferred: Arc::new(move |_connection_id: &str, path: &Path| {
                counter.fetch_add(1, Ordering::SeqCst);
                seen.lock().unwrap().contains(path)
            }),
            policy: ELECTRON_POLICY,
            scan_batch,
        });
        Harness { hub, clock, probe, lister, transferred, predicate_calls }
    }

    /// Starts a watcher and runs one tick so a small scan finishes.
    pub fn start(&mut self, connection_id: &str, folder: &Path) -> (SourceHandle, Vec<HubOutput>) {
        let handle = SourceHandle::default();
        self.hub.start(connection_id, folder, handle.source()).expect("start succeeds");
        let outputs = self.hub.tick();
        (handle, outputs)
    }

    pub fn mark_transferred(&self, path: &Path) {
        self.transferred.lock().unwrap().insert(path.to_path_buf());
    }

    /// Ticks now, then at every deadline up to `ms` later, then at the
    /// target. Returns every output in order.
    pub fn advance(&mut self, ms: u64) -> Vec<HubOutput> {
        let target = Duration::from_millis(self.clock.now_ms() + ms);
        let mut outputs = self.hub.tick();
        let mut guard = 0u64;
        while let Some(deadline) = self.hub.next_deadline() {
            if deadline > target {
                break;
            }
            if deadline > self.clock.now() {
                self.clock.set(deadline);
            }
            outputs.extend(self.hub.tick());
            guard += 1;
            assert!(guard < 5_000_000, "the hub never ran out of due work");
        }
        self.clock.set(target);
        outputs.extend(self.hub.tick());
        outputs
    }
}

pub fn ready_paths(outputs: &[HubOutput]) -> Vec<PathBuf> {
    outputs
        .iter()
        .filter_map(|output| match output {
            HubOutput::Ready { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect()
}

pub fn ready(outputs: &[HubOutput]) -> Vec<(String, PathBuf, bool)> {
    outputs
        .iter()
        .filter_map(|output| match output {
            HubOutput::Ready { connection_id, path, initial } => Some((connection_id.clone(), path.clone(), *initial)),
            _ => None,
        })
        .collect()
}

pub fn status_changes(outputs: &[HubOutput]) -> usize {
    outputs.iter().filter(|output| matches!(output, HubOutput::StatusChanged)).count()
}
