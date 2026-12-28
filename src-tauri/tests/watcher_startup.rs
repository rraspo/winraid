//! Acceptance tests for which watchers can start and which start at launch.
//! Each test names the JavaScript test it mirrors in
//! `electron/watcher-startup.test.js` or `electron/watchable.test.js`.
//!
//! The three `stoppedWatchers` config tests are parity checks against the
//! config store, which is already implemented; they pass today.

use std::cell::RefCell;
use std::io;
use std::path::Path;

use serde_json::json;
use winraid_lib::config::{Config, ConfigError, CONFIG_SET_ALLOWLIST};
use winraid_lib::watcher::{
    describe_blocked_watcher, plan_launch_watchers, watchable_connections, with_watch_intent, BlockReason,
    BlockedWatcher, LaunchPlan, WatchConnection, Watchable,
};

fn folder_exists(path: &Path) -> io::Result<bool> {
    Ok(path == Path::new(r"C:\present") || path == Path::new(r"C:\also-present"))
}

fn connection(id: &str, name: &str, folder: &str) -> WatchConnection {
    WatchConnection {
        id: id.to_string(),
        name: name.to_string(),
        local_folder: if folder.is_empty() { None } else { Some(folder.to_string()) },
    }
}

fn connections() -> Vec<WatchConnection> {
    vec![
        connection("c1", "Atlas", r"C:\present"),
        connection("c2", "Vault", r"C:\also-present"),
        connection("c3", "Archive", r"C:\gone"),
        connection("c4", "Remote", ""),
    ]
}

fn blocked(id: &str, name: &str, reason: BlockReason) -> BlockedWatcher {
    BlockedWatcher { id: id.to_string(), name: name.to_string(), reason }
}

fn ids(list: &[WatchConnection]) -> Vec<&str> {
    list.iter().map(|connection| connection.id.as_str()).collect()
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|item| item.to_string()).collect()
}

// ---------------------------------------------------------------------------
// planLaunchWatchers — which watchers start when the app launches
// ---------------------------------------------------------------------------

// JS: planLaunchWatchers › starts every connection with a present folder when nothing was stopped
#[test]
fn starts_every_connection_with_a_present_folder_when_nothing_was_stopped() {
    let plan = plan_launch_watchers(&connections(), Some(&[]), folder_exists);
    assert_eq!(ids(&plan.startable), ["c1", "c2"]);
}

// JS: planLaunchWatchers › treats a missing stopped list as nothing stopped (configs written before the list existed)
#[test]
fn treats_a_missing_stopped_list_as_nothing_stopped() {
    let plan = plan_launch_watchers(&connections(), None, folder_exists);
    assert_eq!(ids(&plan.startable), ["c1", "c2"]);
}

// JS: planLaunchWatchers › reports each unwatchable connection with its reason rather than dropping it
#[test]
fn reports_each_unwatchable_connection_with_its_reason() {
    let plan = plan_launch_watchers(&connections(), Some(&[]), folder_exists);
    assert_eq!(
        plan.blocked,
        vec![blocked("c3", "Archive", BlockReason::FolderMissing), blocked("c4", "Remote", BlockReason::NoFolder)]
    );
}

// JS: planLaunchWatchers › does not start a connection the user stopped, even with its folder present
#[test]
fn does_not_start_a_connection_the_user_stopped() {
    let plan = plan_launch_watchers(&connections(), Some(&strings(&["c2"])), folder_exists);
    assert_eq!(ids(&plan.startable), ["c1"]);
    assert_eq!(plan.stopped, strings(&["c2"]));
}

// JS: planLaunchWatchers › does not report a user-stopped connection as blocked — stopping is not a failure
#[test]
fn does_not_report_a_user_stopped_connection_as_blocked() {
    let plan = plan_launch_watchers(&connections(), Some(&strings(&["c3"])), folder_exists);
    assert_eq!(plan.blocked.iter().map(|entry| entry.id.as_str()).collect::<Vec<_>>(), ["c4"]);
    assert_eq!(plan.stopped, strings(&["c3"]));
}

// JS: planLaunchWatchers › ignores stopped ids that no longer match any connection
#[test]
fn ignores_stopped_ids_that_no_longer_match_any_connection() {
    let plan = plan_launch_watchers(&connections(), Some(&strings(&["deleted-long-ago"])), folder_exists);
    assert_eq!(ids(&plan.startable), ["c1", "c2"]);
    assert!(plan.stopped.is_empty());
}

// JS: planLaunchWatchers › treats a folder check that throws as a missing folder
#[test]
fn treats_a_folder_check_that_fails_as_a_missing_folder() {
    let plan = plan_launch_watchers(&[connection("c1", "Atlas", r"C:\locked")], Some(&[]), |_: &Path| {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "EACCES"))
    });
    assert!(plan.startable.is_empty());
    assert_eq!(plan.blocked, vec![blocked("c1", "Atlas", BlockReason::FolderMissing)]);
}

// JS: planLaunchWatchers › handles a config with no connections
#[test]
fn handles_a_config_with_no_connections() {
    let none = WatchConnection::list_from_config(&json!({ "stoppedWatchers": [] }));
    assert!(none.is_empty());
    assert_eq!(plan_launch_watchers(&none, Some(&[]), folder_exists), LaunchPlan::default());
}

// A stopped connection's folder is never checked.
#[test]
fn does_not_check_the_folder_of_a_stopped_connection() {
    let checked = RefCell::new(Vec::new());
    plan_launch_watchers(&connections(), Some(&strings(&["c1"])), |path: &Path| {
        checked.borrow_mut().push(path.to_path_buf());
        folder_exists(path)
    });
    assert!(!checked.borrow().iter().any(|path| path == Path::new(r"C:\present")));
}

// ---------------------------------------------------------------------------
// withWatchIntent — recording Start and Stop
// ---------------------------------------------------------------------------

// JS: withWatchIntent › adds a connection to the stopped list when the user stops it
#[test]
fn adds_a_connection_to_the_stopped_list_when_the_user_stops_it() {
    assert_eq!(with_watch_intent(Some(&[]), "c1", false), strings(&["c1"]));
}

// JS: withWatchIntent › removes a connection from the stopped list when the user starts it
#[test]
fn removes_a_connection_from_the_stopped_list_when_the_user_starts_it() {
    assert_eq!(with_watch_intent(Some(&strings(&["c1", "c2"])), "c1", true), strings(&["c2"]));
}

// JS: withWatchIntent › never lists the same connection twice
#[test]
fn never_lists_the_same_connection_twice() {
    assert_eq!(with_watch_intent(Some(&strings(&["c1"])), "c1", false), strings(&["c1"]));
}

// JS: withWatchIntent › accepts a missing list
#[test]
fn accepts_a_missing_list() {
    assert_eq!(with_watch_intent(None, "c1", false), strings(&["c1"]));
    assert!(with_watch_intent(None, "c1", true).is_empty());
}

// JS: withWatchIntent › does not mutate the list it was given
// (Rust borrows the list immutably; this pins that the order of the others
// is kept and the stopped one moves to the end.)
#[test]
fn keeps_the_order_of_the_other_ids_and_appends_the_stopped_one() {
    let before = strings(&["c1", "c2", "c3"]);
    assert_eq!(with_watch_intent(Some(&before), "c1", false), strings(&["c2", "c3", "c1"]));
    assert_eq!(with_watch_intent(Some(&before), "c2", true), strings(&["c1", "c3"]));
    assert_eq!(before, strings(&["c1", "c2", "c3"]));
}

// JS: withWatchIntent › round-trips through intent: stop then start leaves the connection auto-starting
#[test]
fn round_trips_through_intent() {
    let stopped = with_watch_intent(Some(&with_watch_intent(Some(&[]), "c2", false)), "c2", true);
    let plan = plan_launch_watchers(&connections(), Some(&stopped), folder_exists);
    assert_eq!(ids(&plan.startable), ["c1", "c2"]);
}

// ---------------------------------------------------------------------------
// stoppedWatchers in config — owned by main, survives a restart (parity checks)
// ---------------------------------------------------------------------------

// JS: stoppedWatchers in config › defaults to an empty list
#[test]
fn stopped_watchers_defaults_to_an_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::load(&dir.path().join("config.json"), None).unwrap();
    assert_eq!(config.get("stoppedWatchers"), Some(json!([])));
}

// JS: stoppedWatchers in config › reads back what was saved after a fresh module load (an app restart)
#[test]
fn stopped_watchers_reads_back_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut first = Config::load(&path, None).unwrap();
    first.set("stoppedWatchers", json!(["c2"])).unwrap();
    drop(first);
    let second = Config::load(&path, None).unwrap();
    assert_eq!(second.get("stoppedWatchers"), Some(json!(["c2"])));
}

// JS: stoppedWatchers in config › is not writable by the renderer — only main records Start and Stop
#[test]
fn stopped_watchers_is_not_writable_by_the_renderer() {
    assert!(!CONFIG_SET_ALLOWLIST.contains(&"stoppedWatchers"));
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::load(&dir.path().join("config.json"), None).unwrap();
    assert!(matches!(
        config.set_from_renderer("stoppedWatchers", json!(["c1"])),
        Err(ConfigError::ForbiddenKey(_))
    ));
}

// ---------------------------------------------------------------------------
// watchableConnections (watchable.test.js › which connections can be watched)
// ---------------------------------------------------------------------------

// JS: which connections can be watched › takes every connection whose watch folder is there
#[test]
fn takes_every_connection_whose_watch_folder_is_there() {
    let Watchable { startable, .. } = watchable_connections(&connections(), folder_exists);
    assert_eq!(ids(&startable), ["c1", "c2"]);
}

// JS: which connections can be watched › does not care what was running before
#[test]
fn does_not_care_what_was_running_before() {
    let first = watchable_connections(&connections(), folder_exists);
    let second = watchable_connections(&connections(), folder_exists);
    assert_eq!(first, second);
    assert_eq!(ids(&second.startable), ["c1", "c2"]);
}

// JS: which connections can be watched › says why a connection cannot be watched
#[test]
fn says_why_a_connection_cannot_be_watched() {
    let Watchable { blocked: list, .. } = watchable_connections(&connections(), folder_exists);
    assert_eq!(
        list,
        vec![blocked("c3", "Archive", BlockReason::FolderMissing), blocked("c4", "Remote", BlockReason::NoFolder)]
    );
}

// JS: which connections can be watched › treats a folder it cannot check as missing rather than throwing
#[test]
fn treats_a_folder_it_cannot_check_as_missing() {
    let result = watchable_connections(&connections()[..1], |_: &Path| {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "EPERM"))
    });
    assert!(result.startable.is_empty());
    assert_eq!(result.blocked, vec![blocked("c1", "Atlas", BlockReason::FolderMissing)]);
}

// JS: which connections can be watched › copes with no connections at all
#[test]
fn copes_with_no_connections_at_all() {
    assert_eq!(watchable_connections(&[], folder_exists), Watchable::default());
}

// A connection without a folder is blocked without asking the filesystem.
#[test]
fn does_not_check_a_connection_without_a_folder() {
    let checked = RefCell::new(0);
    watchable_connections(&[connection("c4", "Remote", "")], |_: &Path| {
        *checked.borrow_mut() += 1;
        Ok(true)
    });
    assert_eq!(*checked.borrow(), 0);
}

// ---------------------------------------------------------------------------
// Reading connections from config, and the blocked-watcher wording
// ---------------------------------------------------------------------------

#[test]
fn reads_connections_from_a_config_document() {
    let config = json!({
        "connections": [
            { "id": "c1", "name": "Atlas", "localFolder": r"C:\Users\user\Videos", "sftp": { "host": "nas.local" } },
            { "id": "c2", "name": "Vault", "localFolder": "" },
            { "id": "c3", "localFolder": null },
            { "name": "no id" },
            "not an object"
        ]
    });
    assert_eq!(
        WatchConnection::list_from_config(&config),
        vec![
            connection("c1", "Atlas", r"C:\Users\user\Videos"),
            connection("c2", "Vault", ""),
            connection("c3", "", ""),
        ]
    );
}

#[test]
fn describes_a_connection_with_no_folder() {
    assert_eq!(
        describe_blocked_watcher(&blocked("c4", "Remote", BlockReason::NoFolder)),
        "Watcher [c4] not started: no watch folder configured"
    );
}

#[test]
fn describes_a_connection_whose_folder_is_missing() {
    assert_eq!(
        describe_blocked_watcher(&blocked("c3", "Archive", BlockReason::FolderMissing)),
        "Watcher [c3] not started: watch folder is missing"
    );
}
