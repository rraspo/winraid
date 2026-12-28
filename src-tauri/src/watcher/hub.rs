//! One watcher per connection over a pluggable event source, so the
//! notify-based source (ReadDirectoryChangesW on Windows) can be swapped for
//! synthetic events in tests.
//!
//! The hub is pull-driven and never blocks: [`WatcherHub::tick`] drains every
//! source, advances each initial scan by at most `scan_batch` directory
//! entries, runs the stability trackers against the injected clock, and
//! returns what happened. The app calls `tick` from a background task at
//! [`WatcherHub::next_deadline`] or when a source signals new events; tests
//! call it after moving a manual clock.
//!
//! Behaviour shared with the Electron watcher (`electron/watcher.js`):
//!
//! - Paths for which [`super::rules::is_ignored_path`] is true are dropped on
//!   arrival, from events and from the scan alike, and the scan does not
//!   descend into an ignored folder.
//! - `Created`, `Modified` and the `to` side of `Renamed` go through the
//!   [`super::stability::StabilityTracker`]; a stable file comes out as
//!   [`HubOutput::Ready`] with `initial: false`.
//! - Starting a connection runs an initial scan of the folder with the
//!   [`DirLister`]: every file found goes through the tracker with
//!   `initial: true`, except files for which the `already_transferred`
//!   predicate answers true, which are skipped before any probing. The
//!   predicate is consulted for scanned files only, never for live events.
//!   Entries that are neither files nor folders are skipped; a subfolder that
//!   cannot be listed gives [`HubOutput::ScanWarning`] and the scan goes on.
//! - Pausing ignores events and the rest of the scan and abandons running
//!   checks without an outcome; resuming does not rescan. A paused watcher
//!   is listed with `watching: false` and phase `Watching`.
//! - Starting a connection that already has a watcher replaces it: the old
//!   source is closed, its tracked paths dropped, its scan resource closed.
//! - Extension filters are not the hub's job: they are applied to
//!   [`HubOutput::Ready`] by the consumer with
//!   [`super::rules::is_extension_blocked`], as `main.js` does today.
//!
//! Where it deliberately differs, beyond the tracker's own differences:
//!
//! - A watch folder that is missing at start, or disappears while watched
//!   (deleted, renamed away, its drive unplugged), puts that watcher in the
//!   named error state [`WatchPhase::Error`] with a [`WatchError`] instead of
//!   still reporting "watching" (the Electron build only logs).
//! - `Removed` (and the `from` side of a rename) cancels a pending check for
//!   that path at once, without probing.
//! - A folder created in, or renamed into, the tree is walked with the
//!   lister and its files are tracked as live events (`initial: false`):
//!   a recursive OS watcher reports one event for a moved-in folder, where
//!   chokidar reported each file. A folder removed or renamed away drops
//!   every tracked path under it.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::rules::is_ignored_path;
use super::stability::{Clock, SizeProbe, Stability, StabilityPolicy, StabilityTracker};

/// One change reported by an [`EventSource`]. Paths are absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    /// A file appeared.
    Created(PathBuf),
    /// A file's content or size changed.
    Modified(PathBuf),
    /// A file was deleted.
    Removed(PathBuf),
    /// A file was renamed or moved within the watched tree.
    Renamed { from: PathBuf, to: PathBuf },
    /// A folder appeared.
    DirCreated(PathBuf),
    /// A folder was deleted.
    DirRemoved(PathBuf),
    /// A folder was renamed or moved within the watched tree.
    DirRenamed { from: PathBuf, to: PathBuf },
    /// The watched folder itself is gone: deleted, renamed away, or its
    /// volume removed. `DirRemoved` or the `from` side of `DirRenamed` naming
    /// the watched folder mean the same.
    RootRemoved,
    /// The source hit an error it recovered from (an overflowed change
    /// buffer, a path it could not read).
    Error { kind: io::ErrorKind, message: String },
}

/// Where a watcher's events come from: the notify-based source in the app,
/// a synthetic queue in tests.
pub trait EventSource: Send {
    /// Starts delivering events for `root` and everything under it. `Err`
    /// with `NotFound` when `root` does not exist.
    fn open(&mut self, root: &Path) -> io::Result<()>;
    /// Every event received since the last call, oldest first. Never blocks.
    fn drain(&mut self) -> Vec<FsEvent>;
    /// Stops delivering. Called once when the watcher stops or is replaced.
    fn close(&mut self);
}

/// The kind of a directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    /// A link, device or anything else; never reported, never descended.
    Other,
}

/// One entry of a directory listing: its base name and kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub kind: EntryKind,
}

/// Lists one directory (not recursive).
pub trait DirLister: Send + Sync {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntry>>;
}

/// Something opened on a watcher's behalf during its initial scan (the
/// remote checker in the Electron build) that must be closed when the
/// watcher stops. A close error is ignored.
pub trait ScanResource: Send {
    fn close(&mut self) -> Result<(), String>;
}

/// Answers whether a scanned file was already transferred for a connection
/// (`connection_id`, absolute path), so the initial scan never re-queues it.
/// In the app it wraps the queue's `shouldSkipOnRescan` check.
pub type AlreadyTransferred = Arc<dyn Fn(&str, &Path) -> bool + Send + Sync>;

/// Everything the hub needs from outside.
pub struct HubDeps {
    pub clock: Arc<dyn Clock>,
    pub probe: Arc<dyn SizeProbe>,
    pub lister: Arc<dyn DirLister>,
    pub already_transferred: AlreadyTransferred,
    pub policy: StabilityPolicy,
    /// Most directory entries one `tick` reads per watcher during an initial
    /// scan, so a large tree never blocks the caller. At least 1.
    pub scan_batch: usize,
}

/// Why a watcher is not watching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchError {
    /// The watch folder does not exist (missing at start, or gone while
    /// watched).
    FolderMissing { folder: PathBuf },
    /// The watch folder exists but could not be opened for watching.
    FolderUnreadable { folder: PathBuf, kind: io::ErrorKind },
}

impl fmt::Display for WatchError {
    /// `Watch folder is missing: <folder>` or
    /// `Watch folder cannot be read: <folder>`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WatchError::FolderMissing { folder } => write!(formatter, "Watch folder is missing: {}", folder.display()),
            WatchError::FolderUnreadable { folder, .. } => {
                write!(formatter, "Watch folder cannot be read: {}", folder.display())
            }
        }
    }
}

impl std::error::Error for WatchError {}

/// What a listed watcher is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchPhase {
    /// Running with nothing being checked (also while paused).
    Watching,
    /// At least one file is being checked for stability.
    Enqueueing,
    /// Stopped by a [`WatchError`].
    Error,
}

/// One watcher as the UI sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatcherState {
    /// Running and not paused.
    pub watching: bool,
    pub folder: Option<PathBuf>,
    pub phase: Option<WatchPhase>,
    /// Base name from the tracker's `current_file` while enqueueing.
    pub file: Option<String>,
    /// Set exactly when `phase` is `Error`.
    pub error: Option<WatchError>,
    /// The initial scan has not finished.
    pub scanning: bool,
}

impl WatcherState {
    /// The `watcher:status` shape the renderer reads, equal to one entry of
    /// `listWatcherStates()`: `{ "watching", "folder", "state", "file" }`
    /// with `state` one of `"watching"`, `"enqueueing"`, `"error"` or `null`
    /// and `folder` the path as a string or `null`. When `error` is set an
    /// `"error"` key carries its message; otherwise there is no such key.
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("watching".to_string(), Value::Bool(self.watching));
        entry.insert(
            "folder".to_string(),
            self.folder.as_ref().map_or(Value::Null, |folder| Value::String(folder.to_string_lossy().into_owned())),
        );
        let state = match self.phase {
            Some(WatchPhase::Watching) => Value::from("watching"),
            Some(WatchPhase::Enqueueing) => Value::from("enqueueing"),
            Some(WatchPhase::Error) => Value::from("error"),
            None => Value::Null,
        };
        entry.insert("state".to_string(), state);
        entry.insert("file".to_string(), self.file.clone().map_or(Value::Null, Value::String));
        if let Some(error) = &self.error {
            entry.insert("error".to_string(), Value::String(error.to_string()));
        }
        Value::Object(entry)
    }
}

/// Every listed watcher as one `watcher:status` object keyed by connection id.
pub fn states_to_json(states: &BTreeMap<String, WatcherState>) -> Value {
    Value::Object(states.iter().map(|(id, state)| (id.clone(), state.to_json())).collect())
}

/// What a `tick` produced, in the order it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubOutput {
    /// A file is stable: queue it (after the extension filters).
    Ready { connection_id: String, path: PathBuf, initial: bool },
    /// A file went away before it was stable.
    Gone { connection_id: String, path: PathBuf },
    /// A file stayed unreadable and was dropped.
    Unreadable { connection_id: String, path: PathBuf, kind: io::ErrorKind },
    /// A file was deleted (or renamed away; `path` is the old name).
    Deleted { connection_id: String, path: PathBuf },
    /// A folder appeared.
    DirCreated { connection_id: String, path: PathBuf },
    /// A folder was deleted (or renamed away).
    DirDeleted { connection_id: String, path: PathBuf },
    /// The source reported an error it recovered from; the watcher goes on.
    SourceError { connection_id: String, message: String },
    /// A folder could not be listed during a scan; the scan goes on.
    ScanWarning { connection_id: String, dir: PathBuf, kind: io::ErrorKind },
    /// The watch folder is gone: the watcher is now in the error state.
    FolderLost { connection_id: String, error: WatchError },
    /// Some watcher's [`WatcherState`] changed (a check started or the last
    /// one ended, a scan finished, an error state was entered): push
    /// `watcher:status`.
    StatusChanged,
}

/// The watcher manager the shim's `watcher:*` handlers talk to.
pub trait WatcherHub {
    /// Starts (or replaces) the watcher for `connection_id` on `folder`,
    /// opening `source` on it and beginning the initial scan on the next
    /// `tick`. When the source cannot be opened the watcher is still listed,
    /// with phase `Error` and the reason, and that reason is returned:
    /// `NotFound` gives [`WatchError::FolderMissing`], anything else
    /// [`WatchError::FolderUnreadable`].
    fn start(&mut self, connection_id: &str, folder: &Path, source: Box<dyn EventSource>) -> Result<(), WatchError>;
    /// Stops and unlists one watcher: closes its source and scan resource and
    /// drops its tracked paths. Unknown ids are ignored.
    fn stop(&mut self, connection_id: &str);
    /// Stops every watcher.
    fn stop_all(&mut self);
    /// Suspends one watcher (unknown ids are ignored).
    fn pause(&mut self, connection_id: &str);
    /// Resumes one watcher (unknown ids are ignored).
    fn resume(&mut self, connection_id: &str);
    /// Listed, running and not paused.
    fn is_watching(&self, connection_id: &str) -> bool;
    /// Every listed watcher, including ones in the error state.
    fn states(&self) -> BTreeMap<String, WatcherState>;
    /// Hands the watcher a resource to close when it stops, replacing (and
    /// closing) any earlier one. Ignored for an unknown id.
    fn attach_scan_resource(&mut self, connection_id: &str, resource: Box<dyn ScanResource>);
    /// Does all work due now; see the module docs.
    fn tick(&mut self) -> Vec<HubOutput>;
    /// When `tick` next has work without new events: now while a scan is
    /// unfinished, else the trackers' earliest deadline, else `None`.
    fn next_deadline(&self) -> Option<Duration>;
}

/// The hub implementation.
pub struct Hub {
    clock: Arc<dyn Clock>,
    probe: Arc<dyn SizeProbe>,
    lister: Arc<dyn DirLister>,
    already_transferred: AlreadyTransferred,
    policy: StabilityPolicy,
    scan_batch: usize,
    watchers: BTreeMap<String, Watcher>,
}

/// One connection's watcher.
struct Watcher {
    folder: PathBuf,
    /// `None` once the watcher is in the error state.
    source: Option<Box<dyn EventSource>>,
    tracker: StabilityTracker,
    paused: bool,
    error: Option<WatchError>,
    /// The initial scan, while it is unfinished.
    scan: Option<Walk>,
    /// Folders created or renamed into the tree, still being walked.
    walks: VecDeque<Walk>,
    resource: Option<Box<dyn ScanResource>>,
}

/// A breadth-limited walk of one folder tree: folders still to list and
/// entries listed but not judged yet.
struct Walk {
    initial: bool,
    root: PathBuf,
    dirs: Vec<PathBuf>,
    entries: VecDeque<(PathBuf, DirEntry)>,
}

impl Walk {
    fn new(root: &Path, initial: bool) -> Walk {
        Walk { initial, root: root.to_path_buf(), dirs: vec![root.to_path_buf()], entries: VecDeque::new() }
    }

    fn done(&self) -> bool {
        self.dirs.is_empty() && self.entries.is_empty()
    }
}

/// What a walk step asks of its watcher besides tracking files.
enum WalkStop {
    /// The budget ran out or the walk finished.
    Paused,
    /// The watch folder itself is gone.
    FolderLost,
}

impl Watcher {
    fn close(&mut self) {
        if let Some(mut source) = self.source.take() {
            source.close();
        }
        if let Some(mut resource) = self.resource.take() {
            let _ = resource.close();
        }
        self.tracker.clear();
        self.scan = None;
        self.walks.clear();
    }

    fn enter_error(&mut self, error: WatchError) {
        self.close();
        self.error = Some(error);
    }

    fn is_root_lost(&self, event: &FsEvent) -> bool {
        match event {
            FsEvent::RootRemoved => true,
            FsEvent::DirRemoved(path) | FsEvent::Removed(path) => path == &self.folder,
            FsEvent::DirRenamed { from, .. } | FsEvent::Renamed { from, .. } => from == &self.folder,
            _ => false,
        }
    }

    fn state(&self) -> WatcherState {
        let phase = if self.error.is_some() {
            WatchPhase::Error
        } else if self.tracker.checking() > 0 {
            WatchPhase::Enqueueing
        } else {
            WatchPhase::Watching
        };
        WatcherState {
            watching: self.error.is_none() && !self.paused,
            folder: Some(self.folder.clone()),
            phase: Some(phase),
            file: if phase == WatchPhase::Enqueueing { self.tracker.current_file() } else { None },
            error: self.error.clone(),
            scanning: self.scan.is_some(),
        }
    }

    fn has_walk_work(&self) -> bool {
        self.error.is_none() && !self.paused && (self.scan.is_some() || !self.walks.is_empty())
    }
}

impl Hub {
    pub fn new(deps: HubDeps) -> Hub {
        Hub {
            clock: deps.clock,
            probe: deps.probe,
            lister: deps.lister,
            already_transferred: deps.already_transferred,
            policy: deps.policy,
            scan_batch: deps.scan_batch.max(1),
            watchers: BTreeMap::new(),
        }
    }

    /// Handles one live event for a running, unpaused watcher.
    fn handle_event(watcher: &mut Watcher, id: &str, event: FsEvent, outputs: &mut Vec<HubOutput>) {
        let root = watcher.folder.clone();
        let relevant = |path: &Path| path != root && !is_ignored_path(&root, path);
        match event {
            FsEvent::Created(path) | FsEvent::Modified(path) => {
                if relevant(&path) {
                    watcher.tracker.note_event(path, false);
                }
            }
            FsEvent::Removed(path) => {
                if relevant(&path) {
                    watcher.tracker.forget(&path);
                    outputs.push(HubOutput::Deleted { connection_id: id.to_string(), path });
                }
            }
            FsEvent::Renamed { from, to } => {
                if relevant(&from) {
                    watcher.tracker.forget(&from);
                    outputs.push(HubOutput::Deleted { connection_id: id.to_string(), path: from });
                }
                if relevant(&to) {
                    watcher.tracker.note_event(to, false);
                }
            }
            FsEvent::DirCreated(path) => {
                if relevant(&path) {
                    watcher.walks.push_back(Walk::new(&path, false));
                    outputs.push(HubOutput::DirCreated { connection_id: id.to_string(), path });
                }
            }
            FsEvent::DirRemoved(path) => {
                if relevant(&path) {
                    watcher.tracker.forget_under(&path);
                    outputs.push(HubOutput::DirDeleted { connection_id: id.to_string(), path });
                }
            }
            FsEvent::DirRenamed { from, to } => {
                if relevant(&from) {
                    watcher.tracker.forget_under(&from);
                    outputs.push(HubOutput::DirDeleted { connection_id: id.to_string(), path: from });
                }
                if relevant(&to) {
                    watcher.walks.push_back(Walk::new(&to, false));
                    outputs.push(HubOutput::DirCreated { connection_id: id.to_string(), path: to });
                }
            }
            FsEvent::Error { message, .. } => {
                outputs.push(HubOutput::SourceError { connection_id: id.to_string(), message });
            }
            FsEvent::RootRemoved => {}
        }
    }

    /// Advances one walk by at most `budget` steps (a listing or one judged
    /// entry each).
    fn advance_walk(
        &self,
        walk: &mut Walk,
        tracker: &mut StabilityTracker,
        id: &str,
        budget: &mut usize,
        outputs: &mut Vec<HubOutput>,
    ) -> WalkStop {
        while *budget > 0 {
            if let Some((dir, entry)) = walk.entries.pop_front() {
                *budget -= 1;
                let path = dir.join(&entry.name);
                if is_ignored_path(&walk.root, &path) {
                    continue;
                }
                match entry.kind {
                    EntryKind::File => {
                        if walk.initial && (self.already_transferred)(id, &path) {
                            continue;
                        }
                        tracker.note_event(path, walk.initial);
                    }
                    EntryKind::Dir => walk.dirs.push(path),
                    EntryKind::Other => {}
                }
            } else if let Some(dir) = walk.dirs.pop() {
                *budget -= 1;
                match self.lister.list(&dir) {
                    Ok(listed) => walk.entries.extend(listed.into_iter().map(|entry| (dir.clone(), entry))),
                    Err(error) => {
                        let is_root = dir == walk.root;
                        let missing = error.kind() == io::ErrorKind::NotFound;
                        if walk.initial && is_root && missing {
                            return WalkStop::FolderLost;
                        }
                        // A folder moved in and straight out again is not worth a warning.
                        if walk.initial || !missing {
                            outputs.push(HubOutput::ScanWarning {
                                connection_id: id.to_string(),
                                dir,
                                kind: error.kind(),
                            });
                        }
                    }
                }
            } else {
                break;
            }
        }
        WalkStop::Paused
    }

    /// Runs one watcher's share of a tick.
    fn tick_watcher(&self, id: &str, watcher: &mut Watcher, outputs: &mut Vec<HubOutput>) {
        if watcher.error.is_some() {
            return;
        }
        let events = watcher.source.as_mut().map(|source| source.drain()).unwrap_or_default();
        for event in events {
            if watcher.is_root_lost(&event) {
                Self::lose_folder(watcher, id, outputs);
                return;
            }
            if !watcher.paused {
                Self::handle_event(watcher, id, event, outputs);
            }
        }
        if watcher.paused {
            return;
        }

        let mut budget = self.scan_batch;
        if let Some(mut scan) = watcher.scan.take() {
            match self.advance_walk(&mut scan, &mut watcher.tracker, id, &mut budget, outputs) {
                WalkStop::FolderLost => {
                    Self::lose_folder(watcher, id, outputs);
                    return;
                }
                WalkStop::Paused => {
                    if !scan.done() {
                        watcher.scan = Some(scan);
                    }
                }
            }
        }
        while budget > 0 {
            let Some(mut walk) = watcher.walks.pop_front() else { break };
            self.advance_walk(&mut walk, &mut watcher.tracker, id, &mut budget, outputs);
            if !walk.done() {
                watcher.walks.push_front(walk);
            }
        }

        for outcome in watcher.tracker.poll() {
            let connection_id = id.to_string();
            outputs.push(match outcome {
                Stability::Ready { path, initial } => HubOutput::Ready { connection_id, path, initial },
                Stability::Gone { path } => HubOutput::Gone { connection_id, path },
                Stability::Unreadable { path, kind } => HubOutput::Unreadable { connection_id, path, kind },
            });
        }
    }

    fn lose_folder(watcher: &mut Watcher, id: &str, outputs: &mut Vec<HubOutput>) {
        let error = WatchError::FolderMissing { folder: watcher.folder.clone() };
        watcher.enter_error(error.clone());
        outputs.push(HubOutput::FolderLost { connection_id: id.to_string(), error });
    }
}

impl WatcherHub for Hub {
    fn start(&mut self, connection_id: &str, folder: &Path, mut source: Box<dyn EventSource>) -> Result<(), WatchError> {
        self.stop(connection_id);
        let tracker = StabilityTracker::new(self.policy, self.clock.clone(), self.probe.clone());
        let mut watcher = Watcher {
            folder: folder.to_path_buf(),
            source: None,
            tracker,
            paused: false,
            error: None,
            scan: None,
            walks: VecDeque::new(),
            resource: None,
        };
        let result = match source.open(folder) {
            Ok(()) => {
                watcher.source = Some(source);
                watcher.scan = Some(Walk::new(folder, true));
                Ok(())
            }
            Err(error) => {
                let error = if error.kind() == io::ErrorKind::NotFound {
                    WatchError::FolderMissing { folder: folder.to_path_buf() }
                } else {
                    WatchError::FolderUnreadable { folder: folder.to_path_buf(), kind: error.kind() }
                };
                watcher.error = Some(error.clone());
                Err(error)
            }
        };
        self.watchers.insert(connection_id.to_string(), watcher);
        result
    }

    fn stop(&mut self, connection_id: &str) {
        if let Some(mut watcher) = self.watchers.remove(connection_id) {
            watcher.close();
        }
    }

    fn stop_all(&mut self) {
        for (_, mut watcher) in std::mem::take(&mut self.watchers) {
            watcher.close();
        }
    }

    fn pause(&mut self, connection_id: &str) {
        if let Some(watcher) = self.watchers.get_mut(connection_id) {
            watcher.paused = true;
            watcher.tracker.clear();
            watcher.scan = None;
            watcher.walks.clear();
        }
    }

    fn resume(&mut self, connection_id: &str) {
        if let Some(watcher) = self.watchers.get_mut(connection_id) {
            watcher.paused = false;
        }
    }

    fn is_watching(&self, connection_id: &str) -> bool {
        self.watchers.get(connection_id).is_some_and(|watcher| watcher.error.is_none() && !watcher.paused)
    }

    fn states(&self) -> BTreeMap<String, WatcherState> {
        self.watchers.iter().map(|(id, watcher)| (id.clone(), watcher.state())).collect()
    }

    fn attach_scan_resource(&mut self, connection_id: &str, resource: Box<dyn ScanResource>) {
        if let Some(watcher) = self.watchers.get_mut(connection_id) {
            if let Some(mut earlier) = watcher.resource.replace(resource) {
                let _ = earlier.close();
            }
        }
    }

    fn tick(&mut self) -> Vec<HubOutput> {
        let before = self.states();
        let mut outputs = Vec::new();
        let mut watchers = std::mem::take(&mut self.watchers);
        for (id, watcher) in watchers.iter_mut() {
            self.tick_watcher(id, watcher, &mut outputs);
        }
        self.watchers = watchers;
        if self.states() != before {
            outputs.push(HubOutput::StatusChanged);
        }
        outputs
    }

    fn next_deadline(&self) -> Option<Duration> {
        let active = self.watchers.values().filter(|watcher| watcher.error.is_none() && !watcher.paused);
        let mut earliest: Option<Duration> = None;
        for watcher in active {
            let due = if watcher.has_walk_work() { Some(self.clock.now()) } else { watcher.tracker.next_deadline() };
            earliest = match (earliest, due) {
                (Some(current), Some(due)) => Some(current.min(due)),
                (current, due) => current.or(due),
            };
        }
        earliest
    }
}
