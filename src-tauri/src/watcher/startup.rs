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
        let Some(entries) = config.get("connections").and_then(Value::as_array) else { return Vec::new() };
        entries.iter().filter_map(WatchConnection::from_record).collect()
    }

    /// One connection record, or `None` when it has no string `id`.
    pub fn from_record(record: &Value) -> Option<WatchConnection> {
        let id = record.get("id")?.as_str()?.to_string();
        let name = record.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        let local_folder =
            record.get("localFolder").and_then(Value::as_str).filter(|folder| !folder.is_empty()).map(str::to_string);
        Some(WatchConnection { id, name, local_folder })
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
    let mut watchable = Watchable::default();
    for connection in connections {
        let reason = match &connection.local_folder {
            None => Some(BlockReason::NoFolder),
            Some(folder) => match folder_exists(Path::new(folder)) {
                Ok(true) => None,
                _ => Some(BlockReason::FolderMissing),
            },
        };
        match reason {
            None => watchable.startable.push(connection.clone()),
            Some(reason) => watchable.blocked.push(BlockedWatcher {
                id: connection.id.clone(),
                name: connection.name.clone(),
                reason,
            }),
        }
    }
    watchable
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
    let stopped_ids = stopped_ids.unwrap_or_default();
    let mut stopped = Vec::new();
    let mut remaining = Vec::new();
    for connection in connections {
        if stopped_ids.contains(&connection.id) {
            stopped.push(connection.id.clone());
        } else {
            remaining.push(connection.clone());
        }
    }
    let Watchable { startable, blocked } = watchable_connections(&remaining, folder_exists);
    LaunchPlan { startable, blocked, stopped }
}

/// The new `stoppedWatchers` list after the user starts (`watching = true`)
/// or stops a connection: the other ids keep their order, the connection is
/// removed, and appended once when stopped. `None` reads as empty. Equal to
/// `withWatchIntent`.
pub fn with_watch_intent(stopped_ids: Option<&[String]>, connection_id: &str, watching: bool) -> Vec<String> {
    let mut others: Vec<String> =
        stopped_ids.unwrap_or_default().iter().filter(|id| id.as_str() != connection_id).cloned().collect();
    if !watching {
        others.push(connection_id.to_string());
    }
    others
}

/// The one log line for a connection that could not be watched:
/// `Watcher [<id>] not started: no watch folder configured` or
/// `Watcher [<id>] not started: watch folder is missing`. Equal to
/// `describeBlockedWatcher`.
pub fn describe_blocked_watcher(entry: &BlockedWatcher) -> String {
    let why = match entry.reason {
        BlockReason::NoFolder => "no watch folder configured",
        BlockReason::FolderMissing => "watch folder is missing",
    };
    format!("Watcher [{}] not started: {why}", entry.id)
}
