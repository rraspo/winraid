//! Folder watching, ported from the Electron build's `electron/watcher.js`,
//! `watcher-startup.js`, `watchable.js`, `folder-mode.js` and
//! `watch-rules.js`.
//!
//! The pure decisions ([`rules`], [`folder_mode`], [`startup`]) mirror their
//! JavaScript counterparts case for case. [`stability`] and [`hub`] carry the
//! watcher itself behind injected time, file sizes, directory listings and
//! event sources, so every behaviour is testable without a real filesystem;
//! their module docs list the few places where the port deliberately fixes
//! the Electron build's behaviour instead of copying it. [`live`] puts the
//! real filesystem behind those injected traits and [`service`] runs the hub
//! on a background thread in the app.

pub mod folder_mode;
pub mod hub;
pub mod live;
pub mod rules;
pub mod service;
pub mod stability;
pub mod startup;

pub use folder_mode::{deletes_local_after_upload, should_prune_empty_dirs, FolderModeSettings};
pub use hub::{
    states_to_json, AlreadyTransferred, DirEntry, DirLister, EntryKind, EventSource, FsEvent, Hub, HubDeps,
    HubOutput, ScanResource, WatchError, WatchPhase, WatcherHub, WatcherState,
};
pub use rules::{is_extension_blocked, is_ignored_name, is_ignored_path, ExtensionFilter};
pub use stability::{Clock, SizeProbe, Stability, StabilityPolicy, StabilityTracker, ELECTRON_POLICY};
pub use startup::{
    describe_blocked_watcher, plan_launch_watchers, watchable_connections, with_watch_intent, BlockReason,
    BlockedWatcher, LaunchPlan, WatchConnection, Watchable,
};
