//! Which watchers may start and which start at launch, equal to
//! `electron/watchable.js` and `electron/watcher-startup.js`.
//!
//! Watcher on/off intent survives a restart as the top-level config list
//! `stoppedWatchers`: the ids of connections the user explicitly stopped.
//! Everything else auto-starts when its folder is present, so a config
//! without the list starts every connection. The list is the backend's
//! alone (it is not in the renderer allowlist).

use std::io;
use std::path::Path;

use serde_json::Value;

/// The parts of a connection record the watcher decisions read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchConnection {
    /// `id`.
    pub id: String,
    /// `name`; empty when absent.
    pub name: String,
    /// `localFolder`; `None` when absent, `null`, not a string or empty.
    pub local_folder: Option<String>,
}

impl WatchConnection {
    /// The connections of a whole config document (`connections`), in file
    /// order. A missing or non-list `connections` reads as no connections; an
    /// entry without a string `id` is skipped.
    pub fn list_from_config(config: &Value) -> Vec<WatchConnection> {
        let _ = config;
        unimplemented!()
    }
}

/// Why a connection cannot be watched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockReason {
    /// No watch folder configured (`"no-folder"` in the Electron build).
    NoFolder,
    /// A folder is configured but is not there, or could not be checked
    /// (`"folder-missing"`).
    FolderMissing,
}

/// A connection that cannot be watched, with its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedWatcher {
    pub id: String,
    pub name: String,
    pub reason: BlockReason,
}

/// Connections split into the ones that can be watched and the ones that
/// cannot, both in input order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watchable {
    pub startable: Vec<WatchConnection>,
    pub blocked: Vec<BlockedWatcher>,
}

/// Decides from the connections themselves (never from what was running
/// before) which can have a watcher: a configured folder for which
/// `folder_exists` answers `Ok(true)`. `Ok(false)` and any `Err` mean
/// [`BlockReason::FolderMissing`]; no folder means [`BlockReason::NoFolder`]
/// and `folder_exists` is not called for it. Equal to `watchableConnections`.
pub fn watchable_connections<F>(connections: &[WatchConnection], folder_exists: F) -> Watchable
where
    F: Fn(&Path) -> io::Result<bool>,
{
    let _ = (connections, folder_exists);
    unimplemented!()
}

/// What happens to each connection when the app launches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Start these, in input order.
    pub startable: Vec<WatchConnection>,
    /// Could not be watched; each is logged with [`describe_blocked_watcher`].
    pub blocked: Vec<BlockedWatcher>,
    /// Ids the user stopped, in input order. Never also listed as blocked:
    /// stopping is not a failure.
    pub stopped: Vec<String>,
}

/// Launch plan: a connection whose id is in `stopped_ids` is not started
/// (and its folder is not checked); the rest go through
/// [`watchable_connections`]. `None` means nothing was stopped (configs
/// written before the list existed). Stopped ids that match no connection
/// are ignored. Equal to `planLaunchWatchers`.
pub fn plan_launch_watchers<F>(
    connections: &[WatchConnection],
    stopped_ids: Option<&[String]>,
    folder_exists: F,
) -> LaunchPlan
where
    F: Fn(&Path) -> io::Result<bool>,
{
    let _ = (connections, stopped_ids, folder_exists);
    unimplemented!()
}

/// The new `stoppedWatchers` list after the user starts (`watching = true`)
/// or stops a connection: the other ids keep their order, the connection is
/// removed, and appended once when stopped. `None` reads as empty. Equal to
/// `withWatchIntent`.
pub fn with_watch_intent(stopped_ids: Option<&[String]>, connection_id: &str, watching: bool) -> Vec<String> {
    let _ = (stopped_ids, connection_id, watching);
    unimplemented!()
}

/// The one log line for a connection that could not be watched:
/// `Watcher [<id>] not started: no watch folder configured` or
/// `Watcher [<id>] not started: watch folder is missing`. Equal to
/// `describeBlockedWatcher`.
pub fn describe_blocked_watcher(entry: &BlockedWatcher) -> String {
    let _ = entry;
    unimplemented!()
}
