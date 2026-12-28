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

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::stability::{Clock, SizeProbe, StabilityPolicy};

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
        let _ = formatter;
        unimplemented!()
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
        unimplemented!()
    }
}

/// Every listed watcher as one `watcher:status` object keyed by connection id.
pub fn states_to_json(states: &BTreeMap<String, WatcherState>) -> Value {
    let _ = states;
    unimplemented!()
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
    _private: (),
}

impl Hub {
    pub fn new(deps: HubDeps) -> Hub {
        let _ = deps;
        unimplemented!()
    }
}

impl WatcherHub for Hub {
    fn start(&mut self, connection_id: &str, folder: &Path, source: Box<dyn EventSource>) -> Result<(), WatchError> {
        let _ = (connection_id, folder, source);
        unimplemented!()
    }

    fn stop(&mut self, connection_id: &str) {
        let _ = connection_id;
        unimplemented!()
    }

    fn stop_all(&mut self) {
        unimplemented!()
    }

    fn pause(&mut self, connection_id: &str) {
        let _ = connection_id;
        unimplemented!()
    }

    fn resume(&mut self, connection_id: &str) {
        let _ = connection_id;
        unimplemented!()
    }

    fn is_watching(&self, connection_id: &str) -> bool {
        let _ = connection_id;
        unimplemented!()
    }

    fn states(&self) -> BTreeMap<String, WatcherState> {
        unimplemented!()
    }

    fn attach_scan_resource(&mut self, connection_id: &str, resource: Box<dyn ScanResource>) {
        let _ = (connection_id, resource);
        unimplemented!()
    }

    fn tick(&mut self) -> Vec<HubOutput> {
        unimplemented!()
    }

    fn next_deadline(&self) -> Option<Duration> {
        unimplemented!()
    }
}
