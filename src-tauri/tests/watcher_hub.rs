//! Acceptance tests for the watcher hub, fed by a synthetic event source, an
//! in-memory directory lister, a scripted size probe and a manual clock.
//! Each test names the JavaScript test it mirrors in
//! `electron/watcher.test.js`; tests without a JS counterpart cover what the
//! port adds (large-tree scans, the already-transferred predicate, the named
//! folder-lost state, rename and delete events). Where the port deliberately
//! differs from the Electron build, the comment says how.

mod watcher_support;

use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;
use watcher_support::*;
use winraid_lib::watcher::{
    states_to_json, Clock, FsEvent, HubOutput, WatchError, WatchPhase, WatcherHub, WatcherState,
};

fn movie() -> PathBuf {
    root().join("movie.mkv")
}

fn root_text() -> String {
    root().to_string_lossy().into_owned()
}

fn watching_json(folder: &str) -> serde_json::Value {
    json!({ "watching": true, "folder": folder, "state": "watching", "file": null })
}

fn state(harness: &Harness, id: &str) -> WatcherState {
    harness.hub.states().get(id).cloned().unwrap_or_else(|| panic!("{id} is listed"))
}

fn count<F: Fn(&HubOutput) -> bool>(outputs: &[HubOutput], matches: F) -> usize {
    outputs.iter().filter(|output| matches(output)).count()
}

// ---------------------------------------------------------------------------
// Setting up the event source (JS: chokidar setup)
// ---------------------------------------------------------------------------

// JS: chokidar setup › watches the folder persistently and skips chokidar's own initial add events
#[test]
fn start_opens_the_event_source_on_the_folder_once() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());

    assert_eq!(source.opened(), vec![root()]);
    assert_eq!(source.closed(), 0);
    assert!(harness.hub.is_watching("c1"));
}

// JS: chokidar setup › subscribes to add, change, unlink, unlinkDir, addDir and error
#[test]
fn handles_every_event_kind_without_stopping() {
    let mut harness = Harness::new();
    harness.lister.set(&root().join("New"), vec![]);
    harness.lister.set(&root().join("Renamed"), vec![]);
    let (source, _) = harness.start("c1", &root());

    source.push(FsEvent::Created(root().join("a.mkv")));
    source.push(FsEvent::Modified(root().join("b.mkv")));
    source.push(FsEvent::Removed(root().join("c.mkv")));
    source.push(FsEvent::Renamed { from: root().join("d.mkv"), to: root().join("e.mkv") });
    source.push(FsEvent::DirCreated(root().join("New")));
    source.push(FsEvent::DirRemoved(root().join("Old")));
    source.push(FsEvent::DirRenamed { from: root().join("Before"), to: root().join("Renamed") });
    source.push(FsEvent::Error { kind: io::ErrorKind::Other, message: "buffer overflow".to_string() });
    harness.advance(READY_AFTER_MS);

    assert!(harness.hub.is_watching("c1"));
    assert_eq!(source.closed(), 0);
}

// ---------------------------------------------------------------------------
// Ignore rules at the hub (JS: ignore rules applied by the watcher)
// ---------------------------------------------------------------------------

// JS: ignore rules › ignores dotfiles, .tmp and .part files by their base name
// JS: ignore rules › ignores a dot-folder, so nothing under it is watched
#[test]
fn drops_events_for_ignored_paths_without_probing_them() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let ignored = [
        root().join(".hidden"),
        root().join("x.tmp"),
        root().join("y.part"),
        root().join(".git").join("HEAD"),
        root().join("Season 1").join(".DS_Store"),
    ];
    for path in &ignored {
        harness.probe.set(path, 1);
        source.push(FsEvent::Created(path.clone()));
    }

    let outputs = harness.advance(READY_AFTER_MS + 1000);
    assert!(ready_paths(&outputs).is_empty());
    assert!(harness.probe.calls().is_empty());
}

// JS: ignore rules › judges the watched folder itself by the same rule (a dot-named watch folder is ignored)
// Deliberate difference: a dot-named watch folder is watched normally.
#[test]
fn watches_a_dot_named_watch_folder_normally() {
    let mut harness = Harness::new();
    let dot_root = PathBuf::from(r"C:\Users\user\.sync");
    harness.lister.set(&dot_root, vec![]);
    let (source, _) = harness.start("c1", &dot_root);
    let file = dot_root.join("movie.mkv");
    harness.probe.set(&file, 1);

    source.push(FsEvent::Created(file.clone()));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![file]);
}

// Ignored folders created while watching are not walked.
#[test]
fn does_not_walk_an_ignored_folder_created_while_watching() {
    let mut harness = Harness::new();
    let hidden = root().join(".cache");
    harness.lister.set(&hidden, vec![file("blob.bin")]);
    harness.probe.set(&hidden.join("blob.bin"), 1);
    let (source, _) = harness.start("c1", &root());
    let listed_before = harness.lister.calls();

    source.push(FsEvent::DirCreated(hidden));
    let outputs = harness.advance(READY_AFTER_MS);
    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(harness.lister.calls(), listed_before);
}

// ---------------------------------------------------------------------------
// Reporting stable files (JS: a file is reported once it is stable)
// ---------------------------------------------------------------------------

// JS: a file is reported once it is stable › reports an unchanging file 3500 ms after its add event, not before
// JS: a file is reported once it is stable › logs each reported file at info level
#[test]
fn reports_a_created_file_with_its_connection_3500_ms_after_the_event() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1000);

    source.push(FsEvent::Created(movie()));
    assert!(ready_paths(&harness.advance(READY_AFTER_MS - 1)).is_empty());
    assert_eq!(ready(&harness.advance(1)), vec![("c1".to_string(), movie(), false)]);
}

// JS: a file is reported once it is stable › treats a change event exactly like an add event
#[test]
fn treats_a_modified_event_exactly_like_a_created_event() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1000);

    source.push(FsEvent::Modified(movie()));
    assert_eq!(ready(&harness.advance(READY_AFTER_MS)), vec![("c1".to_string(), movie(), false)]);
}

// JS: a file is reported once it is stable › does not report a growing file until its size has held for three further polls
#[test]
fn does_not_report_a_growing_file_until_it_holds() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.sizes(&movie(), &[100, 200, 300, 400]);

    source.push(FsEvent::Created(movie()));
    assert!(ready_paths(&harness.advance(4999)).is_empty());
    assert_eq!(ready_paths(&harness.advance(1)), vec![movie()]);
}

// ---------------------------------------------------------------------------
// Debounce (JS: debounce)
// ---------------------------------------------------------------------------

// JS: debounce › restarts the 1500 ms wait on every event for the same path and reports once
#[test]
fn repeated_events_restart_the_wait_and_report_once() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1000);

    source.push(FsEvent::Created(movie()));
    harness.advance(1000);
    source.push(FsEvent::Modified(movie()));
    harness.advance(1000);
    source.push(FsEvent::Modified(movie()));

    assert!(ready_paths(&harness.advance(READY_AFTER_MS - 1)).is_empty());
    assert_eq!(ready_paths(&harness.advance(1)), vec![movie()]);
}

// JS: debounce › debounces each path on its own
#[test]
fn debounces_each_path_on_its_own() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let first = root().join("a.mkv");
    let second = root().join("b.mkv");
    harness.probe.set(&first, 1);
    harness.probe.set(&second, 2);

    source.push(FsEvent::Created(first.clone()));
    harness.advance(1000);
    source.push(FsEvent::Created(second.clone()));

    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS - 1000)), vec![first]);
    assert_eq!(ready_paths(&harness.advance(1000)), vec![second]);
}

// JS: debounce › does not report a file added and removed inside the debounce window
#[test]
fn a_file_created_and_removed_inside_the_debounce_is_not_reported() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let flash = root().join("flash.mkv");
    harness.probe.set(&flash, 10);

    source.push(FsEvent::Created(flash.clone()));
    harness.advance(200);
    harness.probe.remove(&flash);
    source.push(FsEvent::Removed(flash.clone()));

    let outputs = harness.advance(READY_AFTER_MS + 5000);
    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(
        count(&outputs, |output| matches!(output, HubOutput::Deleted { path, .. } if path == &flash)),
        1
    );
}

// JS: debounce › does not cancel the pending timer on unlink: the file is dropped only because its first poll finds it gone
// Deliberate difference: Removed cancels the pending check at once; the file
// is never probed and no Gone is reported for it.
#[test]
fn removed_cancels_the_pending_check_without_probing() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let flash = root().join("flash.mkv");
    harness.probe.set(&flash, 10);

    source.push(FsEvent::Created(flash.clone()));
    source.push(FsEvent::Removed(flash.clone()));
    let outputs = harness.advance(READY_AFTER_MS + 5000);

    assert!(harness.probe.calls().is_empty());
    assert_eq!(count(&outputs, |output| matches!(output, HubOutput::Gone { .. })), 0);
}

// Removed also stops a check that is already probing.
#[test]
fn removed_stops_a_check_that_is_already_probing() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 10);

    source.push(FsEvent::Created(movie()));
    harness.advance(DEBOUNCE_MS + POLL_MS);
    let probes_so_far = harness.probe.calls_for(&movie());
    source.push(FsEvent::Removed(movie()));
    let outputs = harness.advance(READY_AFTER_MS + 5000);

    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(harness.probe.calls_for(&movie()), probes_so_far);
    assert_eq!(state(&harness, "c1").phase, Some(WatchPhase::Watching));
}

// JS: debounce › runs a second, parallel stability check when an event arrives after the debounce fired, and reports the file twice
// Deliberate difference: reported once.
#[test]
fn an_event_during_a_check_does_not_report_the_file_twice() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1000);

    source.push(FsEvent::Created(movie()));
    harness.advance(DEBOUNCE_MS + 100);
    source.push(FsEvent::Modified(movie()));

    let outputs = harness.advance(DEBOUNCE_MS + READY_AFTER_MS + 10_000);
    assert_eq!(ready_paths(&outputs), vec![movie()]);
}

// ---------------------------------------------------------------------------
// Files that vanish or are busy (JS: files that vanish or are busy)
// ---------------------------------------------------------------------------

// JS: files that vanish or are busy › drops a file deleted during stability polling, with a warning, and goes back to watching
#[test]
fn reports_gone_for_a_file_that_vanishes_while_checked_and_goes_back_to_watching() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.sizes(&movie(), &[10, 10]);

    source.push(FsEvent::Created(movie()));
    harness.advance(DEBOUNCE_MS + POLL_MS * 2);
    harness.probe.remove(&movie());
    let outputs = harness.advance(POLL_MS * 4);

    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(
        count(&outputs, |output| matches!(output, HubOutput::Gone { connection_id, path } if connection_id == "c1" && path == &movie())),
        1
    );
    assert_eq!(states_to_json(&harness.hub.states())["c1"], watching_json(&root_text()));
}

// JS: files that vanish or are busy › treats EBUSY on a poll the same as a deleted file: that file is dropped, not retried
// Deliberate difference: a busy file keeps being probed and is reported once
// it is readable and stable.
#[test]
fn a_busy_file_is_reported_once_it_is_readable_and_stable() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.script(&movie(), vec![Ok(10), Err(busy()), Ok(10)]);

    source.push(FsEvent::Created(movie()));
    let outputs = harness.advance(READY_AFTER_MS + 10_000);

    assert_eq!(ready_paths(&outputs), vec![movie()]);
    assert_eq!(count(&outputs, |output| matches!(output, HubOutput::Gone { .. })), 0);
}

// JS: files that vanish or are busy › keeps watching after an EBUSY drop: the next event for that file is reported
#[test]
fn keeps_watching_while_a_file_is_busy() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.script(&movie(), vec![Err(busy()), Err(busy()), Ok(10)]);
    let other = root().join("other.mkv");
    harness.probe.set(&other, 5);

    source.push(FsEvent::Created(movie()));
    harness.advance(DEBOUNCE_MS + POLL_MS);
    assert!(harness.hub.is_watching("c1"));
    source.push(FsEvent::Created(other.clone()));

    let reported: HashSet<PathBuf> = ready_paths(&harness.advance(READY_AFTER_MS + 5000)).into_iter().collect();
    assert_eq!(reported, HashSet::from([movie(), other]));
}

// A file that stays unreadable comes out as Unreadable, named with its connection.
#[test]
fn a_file_that_stays_unreadable_is_reported_as_unreadable() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.script(&movie(), vec![Err(io::ErrorKind::PermissionDenied)]);

    source.push(FsEvent::Created(movie()));
    let outputs = harness.advance(DEBOUNCE_MS + POLL_MS * 120);

    assert_eq!(
        count(&outputs, |output| matches!(output,
            HubOutput::Unreadable { connection_id, path, kind }
                if connection_id == "c1" && path == &movie() && *kind == io::ErrorKind::PermissionDenied)),
        1
    );
    assert!(harness.hub.is_watching("c1"));
}

// JS: files that vanish or are busy › logs a chokidar error (EBUSY included) and keeps watching
#[test]
fn reports_a_source_error_and_keeps_watching() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());

    source.push(FsEvent::Error { kind: busy(), message: "resource busy or locked".to_string() });
    let outputs = harness.advance(0);
    assert_eq!(
        count(&outputs, |output| matches!(output,
            HubOutput::SourceError { connection_id, message } if connection_id == "c1" && message.contains("busy"))),
        1
    );
    assert!(harness.hub.is_watching("c1"));
    assert_eq!(source.closed(), 0);

    let after = root().join("after.mkv");
    harness.probe.set(&after, 5);
    source.push(FsEvent::Created(after.clone()));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![after]);
}

// JS: files that vanish or are busy › logs a rejected file callback as an error and keeps reporting later files
// (The hub returns Ready outputs instead of calling back; what the consumer
// does with one never affects later reports.)
#[test]
fn keeps_reporting_later_files_after_a_report() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let first = root().join("a.mkv");
    let second = root().join("b.mkv");
    harness.probe.set(&first, 1);
    harness.probe.set(&second, 2);

    source.push(FsEvent::Created(first.clone()));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![first]);
    source.push(FsEvent::Created(second.clone()));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![second]);
}

// ---------------------------------------------------------------------------
// The watch folder itself (JS: a missing or removed watch folder)
// ---------------------------------------------------------------------------

// JS: a missing or removed watch folder › starts anyway on a folder that does not exist: the scan warns and the state still says watching
// Deliberate difference: start fails with FolderMissing and the watcher is
// listed in the named error state, never as watching.
#[test]
fn starting_on_a_missing_folder_names_the_error() {
    let mut harness = Harness::new();
    let missing = PathBuf::from(r"C:\Users\user\Gone");
    let source = SourceHandle::default();
    source.fail_open(io::ErrorKind::NotFound);

    let result = harness.hub.start("c1", &missing, source.source());

    assert_eq!(result, Err(WatchError::FolderMissing { folder: missing.clone() }));
    assert!(!harness.hub.is_watching("c1"));
    let listed = state(&harness, "c1");
    assert_eq!(listed.phase, Some(WatchPhase::Error));
    assert_eq!(listed.error, Some(WatchError::FolderMissing { folder: missing.clone() }));
    assert!(!listed.watching);
    assert_eq!(
        listed.to_json(),
        json!({
            "watching": false,
            "folder": missing.to_string_lossy(),
            "state": "error",
            "file": null,
            "error": format!("Watch folder is missing: {}", missing.to_string_lossy()),
        })
    );
}

// A folder that exists but cannot be opened is a different named error.
#[test]
fn starting_on_an_unopenable_folder_names_the_error() {
    let mut harness = Harness::new();
    let source = SourceHandle::default();
    source.fail_open(io::ErrorKind::PermissionDenied);

    let result = harness.hub.start("c1", &root(), source.source());

    let expected = WatchError::FolderUnreadable { folder: root(), kind: io::ErrorKind::PermissionDenied };
    assert_eq!(result, Err(expected.clone()));
    assert_eq!(state(&harness, "c1").error, Some(expected.clone()));
    assert_eq!(expected.to_string(), format!("Watch folder cannot be read: {}", root_text()));
}

// JS: a missing or removed watch folder › only logs when the watch folder is removed while running; the state still says watching
// Deliberate difference: the watcher enters the named error state, its
// source is closed and its pending files are dropped.
#[test]
fn the_watch_folder_disappearing_while_watched_is_a_named_error() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);
    source.push(FsEvent::Created(movie()));
    harness.advance(100);

    source.push(FsEvent::RootRemoved);
    let outputs = harness.advance(READY_AFTER_MS);

    let lost = WatchError::FolderMissing { folder: root() };
    assert_eq!(
        count(&outputs, |output| matches!(output,
            HubOutput::FolderLost { connection_id, error } if connection_id == "c1" && error == &lost)),
        1
    );
    assert!(status_changes(&outputs) >= 1);
    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(source.closed(), 1);
    assert!(!harness.hub.is_watching("c1"));
    let listed = state(&harness, "c1");
    assert_eq!(listed.phase, Some(WatchPhase::Error));
    assert_eq!(listed.error, Some(lost));
    assert_eq!(listed.to_json()["state"], json!("error"));
}

// A DirRemoved or DirRenamed naming the watch folder means the same.
#[test]
fn removing_or_renaming_the_watch_folder_itself_is_folder_lost() {
    for event in [
        FsEvent::DirRemoved(root()),
        FsEvent::DirRenamed { from: root(), to: PathBuf::from(r"C:\Users\user\Videos (old)") },
    ] {
        let mut harness = Harness::new();
        let (source, _) = harness.start("c1", &root());
        source.push(event.clone());
        let outputs = harness.advance(0);
        assert_eq!(
            count(&outputs, |output| matches!(output, HubOutput::FolderLost { .. })),
            1,
            "{event:?} must lose the folder"
        );
        assert_eq!(state(&harness, "c1").phase, Some(WatchPhase::Error));
    }
}

// The folder vanishing between opening the source and the first scan.
#[test]
fn the_watch_folder_missing_at_the_first_scan_is_folder_lost() {
    let mut harness = Harness::new();
    harness.lister.fail(&root(), io::ErrorKind::NotFound);
    let (_source, outputs) = harness.start("c1", &root());

    assert_eq!(count(&outputs, |output| matches!(output, HubOutput::FolderLost { .. })), 1);
    assert_eq!(state(&harness, "c1").error, Some(WatchError::FolderMissing { folder: root() }));
}

// Starting again after the folder came back recovers.
#[test]
fn starting_again_after_the_folder_returns_recovers() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    source.push(FsEvent::RootRemoved);
    harness.advance(0);

    let (_again, _) = harness.start("c1", &root());
    assert!(harness.hub.is_watching("c1"));
    assert_eq!(states_to_json(&harness.hub.states())["c1"], watching_json(&root_text()));
}

// JS: a missing or removed watch folder › logs unlink, unlinkDir and addDir events without reporting anything
#[test]
fn reports_deletes_and_folder_events_without_reporting_files() {
    let mut harness = Harness::new();
    harness.lister.set(&root().join("Season 2"), vec![]);
    let (source, _) = harness.start("c1", &root());

    source.push(FsEvent::Removed(root().join("old.mkv")));
    source.push(FsEvent::DirRemoved(root().join("Season 1")));
    source.push(FsEvent::DirCreated(root().join("Season 2")));
    let outputs = harness.advance(READY_AFTER_MS);

    let id = "c1".to_string();
    assert!(outputs.contains(&HubOutput::Deleted { connection_id: id.clone(), path: root().join("old.mkv") }));
    assert!(outputs.contains(&HubOutput::DirDeleted { connection_id: id.clone(), path: root().join("Season 1") }));
    assert!(outputs.contains(&HubOutput::DirCreated { connection_id: id, path: root().join("Season 2") }));
    assert!(ready_paths(&outputs).is_empty());
    assert!(harness.probe.calls().is_empty());
}

// ---------------------------------------------------------------------------
// Initial scan (JS: initial scan of the folder)
// ---------------------------------------------------------------------------

// JS: initial scan of the folder › reports every existing file with isInitial true, walking subfolders
#[test]
fn the_scan_reports_every_existing_file_as_initial() {
    let mut harness = Harness::new();
    let season = root().join("Season 1");
    harness.lister.set(&root(), vec![file("a.mkv"), dir("Season 1")]);
    harness.lister.set(&season, vec![file("e01.mkv")]);
    harness.probe.set(&root().join("a.mkv"), 1);
    harness.probe.set(&season.join("e01.mkv"), 2);

    harness.start("c1", &root());
    let mut reported = ready(&harness.advance(READY_AFTER_MS));
    reported.sort();
    let mut expected = vec![
        ("c1".to_string(), root().join("a.mkv"), true),
        ("c1".to_string(), season.join("e01.mkv"), true),
    ];
    expected.sort();
    assert_eq!(reported, expected);
}

// JS: initial scan of the folder › applies the same ignore rules to the scan and does not descend into dot-folders
#[test]
fn the_scan_applies_the_ignore_rules_and_skips_dot_folders() {
    let mut harness = Harness::new();
    harness.lister.set(
        &root(),
        vec![file("keep.mkv"), file(".hidden"), file("x.tmp"), file("y.part"), dir(".git")],
    );
    harness.lister.set(&root().join(".git"), vec![file("HEAD")]);
    harness.probe.set(&root().join("keep.mkv"), 1);
    harness.probe.set(&root().join(".git").join("HEAD"), 1);

    harness.start("c1", &root());
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![root().join("keep.mkv")]);
}

// JS: initial scan of the folder › skips entries that are neither files nor folders (links, devices)
#[test]
fn the_scan_skips_entries_that_are_neither_files_nor_folders() {
    let mut harness = Harness::new();
    harness.lister.set(&root(), vec![other("shortcut"), file("real.mkv")]);
    harness.probe.set(&root().join("real.mkv"), 1);
    harness.probe.set(&root().join("shortcut"), 1);

    harness.start("c1", &root());
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![root().join("real.mkv")]);
}

// JS: initial scan of the folder › warns about an unreadable subfolder and carries on with the rest
#[test]
fn the_scan_warns_about_an_unreadable_subfolder_and_carries_on() {
    let mut harness = Harness::new();
    harness.lister.set(&root(), vec![dir("locked"), file("ok.mkv")]);
    harness.lister.fail(&root().join("locked"), io::ErrorKind::PermissionDenied);
    harness.probe.set(&root().join("ok.mkv"), 1);

    let (_source, first) = harness.start("c1", &root());
    let mut outputs = first;
    outputs.extend(harness.advance(READY_AFTER_MS));

    assert!(outputs.contains(&HubOutput::ScanWarning {
        connection_id: "c1".to_string(),
        dir: root().join("locked"),
        kind: io::ErrorKind::PermissionDenied,
    }));
    assert_eq!(ready_paths(&outputs), vec![root().join("ok.mkv")]);
    assert!(harness.hub.is_watching("c1"));
}

// JS: initial scan of the folder › reports a status update when the scan finishes
#[test]
fn a_status_change_marks_the_end_of_the_scan() {
    let mut harness = Harness::new();
    let source = SourceHandle::default();
    harness.hub.start("c1", &root(), source.source()).unwrap();
    assert!(state(&harness, "c1").scanning);

    let outputs = harness.hub.tick();
    assert!(status_changes(&outputs) >= 1);
    assert!(!state(&harness, "c1").scanning);
    assert_eq!(states_to_json(&harness.hub.states())["c1"], watching_json(&root_text()));
}

// JS: initial scan of the folder › lets a live event that lands inside the debounce of a scanned file win: reported once, isInitial false
#[test]
fn a_live_event_inside_a_scanned_files_debounce_wins() {
    let mut harness = Harness::new();
    harness.lister.set(&root(), vec![file("a.mkv")]);
    let scanned = root().join("a.mkv");
    harness.probe.set(&scanned, 1);

    let (source, _) = harness.start("c1", &root());
    source.push(FsEvent::Modified(scanned.clone()));
    assert_eq!(ready(&harness.advance(READY_AFTER_MS)), vec![("c1".to_string(), scanned, false)]);
}

// JS: initial scan of the folder › stops scanning when the watcher is stopped mid-scan
#[test]
fn stopping_mid_scan_reports_nothing() {
    let mut harness = Harness::with_batch(1);
    harness.lister.set(&root(), vec![dir("a"), dir("b")]);
    harness.lister.set(&root().join("a"), vec![file("1.mkv")]);
    harness.lister.set(&root().join("b"), vec![file("2.mkv")]);
    harness.probe.set(&root().join("a").join("1.mkv"), 1);
    harness.probe.set(&root().join("b").join("2.mkv"), 1);

    let source = SourceHandle::default();
    harness.hub.start("c1", &root(), source.source()).unwrap();
    harness.hub.tick();
    harness.hub.stop("c1");

    assert!(ready_paths(&harness.advance(READY_AFTER_MS + 1000)).is_empty());
    assert!(harness.probe.calls().is_empty());
}

// JS: initial scan of the folder › logs and survives a scan that fails outright
#[test]
fn a_scan_that_fails_outright_warns_and_keeps_watching() {
    let mut harness = Harness::new();
    harness.lister.fail(&root(), io::ErrorKind::Other);

    let (_source, outputs) = harness.start("c1", &root());
    assert!(outputs.contains(&HubOutput::ScanWarning {
        connection_id: "c1".to_string(),
        dir: root(),
        kind: io::ErrorKind::Other,
    }));
    assert!(harness.hub.is_watching("c1"));
}

// Files the queue already transferred are skipped by the scan, before any probing.
#[test]
fn the_scan_skips_files_already_transferred_without_probing_them() {
    let mut harness = Harness::new();
    harness.lister.set(&root(), vec![file("done.mkv"), file("new.mkv")]);
    harness.probe.set(&root().join("done.mkv"), 1);
    harness.probe.set(&root().join("new.mkv"), 1);
    harness.mark_transferred(&root().join("done.mkv"));

    harness.start("c1", &root());
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![root().join("new.mkv")]);
    assert_eq!(harness.probe.calls_for(&root().join("done.mkv")), 0);
}

// The already-transferred predicate is never consulted for live events.
#[test]
fn live_events_are_reported_even_for_files_already_transferred() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.mark_transferred(&movie());
    harness.probe.set(&movie(), 1);
    let calls_before = harness.predicate_calls.load(Ordering::SeqCst);

    source.push(FsEvent::Created(movie()));
    assert_eq!(ready(&harness.advance(READY_AFTER_MS)), vec![("c1".to_string(), movie(), false)]);
    assert_eq!(harness.predicate_calls.load(Ordering::SeqCst), calls_before);
}

// A 20,000-file tree: the scan is spread over ticks (never blocking the
// caller), reports every new file exactly once as initial, and never
// re-reports a file the queue already transferred.
#[test]
fn a_large_tree_is_scanned_in_batches_without_re_reporting_transferred_files() {
    const DIRS: usize = 100;
    const FILES_PER_DIR: usize = 200;
    const BATCH: usize = 500;
    let mut harness = Harness::with_batch(BATCH);
    harness.lister.set(&root(), (0..DIRS).map(|index| dir(&format!("Folder {index:03}"))).collect());
    let mut expected = HashSet::new();
    let mut transferred = 0usize;
    for dir_index in 0..DIRS {
        let folder = root().join(format!("Folder {dir_index:03}"));
        harness.lister.set(&folder, (0..FILES_PER_DIR).map(|index| file(&format!("clip {index:03}.mp4"))).collect());
        for file_index in 0..FILES_PER_DIR {
            let path = folder.join(format!("clip {file_index:03}.mp4"));
            harness.probe.set(&path, 1000 + file_index as u64);
            if (dir_index * FILES_PER_DIR + file_index) % 4 == 0 {
                harness.mark_transferred(&path);
                transferred += 1;
            } else {
                expected.insert(path);
            }
        }
    }
    assert_eq!(DIRS * FILES_PER_DIR, 20_000);
    assert_eq!(transferred, 5_000);

    let source = SourceHandle::default();
    harness.hub.start("c1", &root(), source.source()).unwrap();
    harness.hub.tick();
    let after_first_tick = harness.predicate_calls.load(Ordering::SeqCst);
    assert!(after_first_tick > 0, "the first tick starts the scan");
    assert!(after_first_tick <= BATCH, "one tick reads at most one batch ({after_first_tick} files judged)");
    assert!(state(&harness, "c1").scanning);
    assert_eq!(harness.hub.next_deadline(), Some(harness.clock.now()));

    let outputs = harness.advance(READY_AFTER_MS + 10_000);
    let reported = ready(&outputs);
    assert!(reported.iter().all(|(id, _, initial)| id == "c1" && *initial));
    let unique: HashSet<PathBuf> = reported.iter().map(|(_, path, _)| path.clone()).collect();
    assert_eq!(reported.len(), unique.len(), "no file is reported twice");
    assert_eq!(unique, expected);
    assert_eq!(harness.probe.calls().len(), expected.len() * 4, "transferred files are never probed");
    assert!(!state(&harness, "c1").scanning);
}

// One huge folder is batched too: a single listing does not mean a single tick.
#[test]
fn a_single_folder_with_20000_files_is_judged_in_batches() {
    const BATCH: usize = 500;
    let mut harness = Harness::with_batch(BATCH);
    harness.lister.set(&root(), (0..20_000).map(|index| file(&format!("photo {index:05}.jpg"))).collect());

    let source = SourceHandle::default();
    harness.hub.start("c1", &root(), source.source()).unwrap();
    harness.hub.tick();
    let judged = harness.predicate_calls.load(Ordering::SeqCst);
    assert!(judged > 0 && judged <= BATCH, "{judged} files judged in the first tick");

    let mut ticks = 1;
    while state(&harness, "c1").scanning {
        harness.hub.tick();
        ticks += 1;
        assert!(ticks <= 20_000, "the scan never finished");
    }
    assert!(ticks >= 20_000 / BATCH);
    assert_eq!(harness.predicate_calls.load(Ordering::SeqCst), 20_000);
}

// ---------------------------------------------------------------------------
// States (JS: watcher states)
// ---------------------------------------------------------------------------

// JS: watcher states › lists nothing before any watcher starts
#[test]
fn lists_nothing_before_any_watcher_starts() {
    let harness = Harness::new();
    assert!(harness.hub.states().is_empty());
    assert!(!harness.hub.is_watching("c1"));
    assert_eq!(states_to_json(&harness.hub.states()), json!({}));
    assert_eq!(harness.hub.next_deadline(), None);
}

// JS: watcher states › lists a started watcher as watching its folder with no current file
#[test]
fn lists_a_started_watcher_as_watching_its_folder() {
    let mut harness = Harness::new();
    harness.start("c1", &root());
    assert_eq!(states_to_json(&harness.hub.states()), json!({ "c1": watching_json(&root_text()) }));
    let listed = state(&harness, "c1");
    assert_eq!(listed.folder, Some(root()));
    assert_eq!(listed.error, None);
    assert!(harness.hub.is_watching("c1"));
}

// JS: watcher states › shows enqueueing and the file name while a file is being checked, then watching again
// JS: watcher states › pushes a status update when checking starts and when it ends
#[test]
fn shows_enqueueing_with_the_file_name_while_checking_then_watching() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);

    source.push(FsEvent::Created(movie()));
    let started = harness.advance(DEBOUNCE_MS);
    assert!(status_changes(&started) >= 1);
    assert_eq!(
        state(&harness, "c1").to_json(),
        json!({ "watching": true, "folder": root_text(), "state": "enqueueing", "file": "movie.mkv" })
    );

    let ended = harness.advance(4 * POLL_MS);
    assert!(status_changes(&ended) >= 1);
    assert_eq!(state(&harness, "c1").to_json(), watching_json(&root_text()));
}

// JS: watcher states › names the most recently started file while several are checked, until all are done
#[test]
fn names_the_most_recently_started_file_while_several_are_checked() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let first = root().join("a.mkv");
    let second = root().join("b.mkv");
    harness.probe.set(&first, 1);
    harness.probe.sizes(&second, &[1, 2]);

    source.push(FsEvent::Created(first.clone()));
    source.push(FsEvent::Created(second));
    harness.advance(DEBOUNCE_MS);
    assert_eq!(state(&harness, "c1").file.as_deref(), Some("b.mkv"));

    assert_eq!(ready_paths(&harness.advance(4 * POLL_MS)), vec![first]);
    let still = state(&harness, "c1");
    assert_eq!((still.phase, still.file.as_deref()), (Some(WatchPhase::Enqueueing), Some("b.mkv")));

    harness.advance(POLL_MS);
    let done = state(&harness, "c1");
    assert_eq!((done.phase, done.file), (Some(WatchPhase::Watching), None));
}

// JS: watcher states › keeps a paused watcher listed with watching false but state still watching
#[test]
fn keeps_a_paused_watcher_listed_with_watching_false() {
    let mut harness = Harness::new();
    harness.start("c1", &root());
    harness.hub.pause("c1");

    assert!(!harness.hub.is_watching("c1"));
    assert_eq!(
        state(&harness, "c1").to_json(),
        json!({ "watching": false, "folder": root_text(), "state": "watching", "file": null })
    );
}

// JS: watcher states › ignores fs events while paused and handles them again after resume
#[test]
fn ignores_events_while_paused_and_handles_them_after_resume() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);

    harness.hub.pause("c1");
    source.push(FsEvent::Created(movie()));
    assert!(ready_paths(&harness.advance(READY_AFTER_MS)).is_empty());

    harness.hub.resume("c1");
    assert!(harness.hub.is_watching("c1"));
    source.push(FsEvent::Created(movie()));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS)), vec![movie()]);
}

// JS: watcher states › abandons a file whose check is running when the watcher is paused
#[test]
fn pausing_abandons_a_running_check() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);

    source.push(FsEvent::Created(movie()));
    harness.advance(DEBOUNCE_MS + POLL_MS);
    harness.hub.pause("c1");
    let mut outputs = harness.advance(READY_AFTER_MS);
    harness.hub.resume("c1");
    outputs.extend(harness.advance(READY_AFTER_MS));

    assert!(ready_paths(&outputs).is_empty());
}

// Resuming does not rescan (the Electron build does not either).
#[test]
fn resuming_does_not_rescan() {
    let mut harness = Harness::new();
    harness.lister.set(&root(), vec![file("a.mkv")]);
    harness.probe.set(&root().join("a.mkv"), 1);
    harness.start("c1", &root());
    harness.advance(READY_AFTER_MS);
    let listed = harness.lister.calls();

    harness.hub.pause("c1");
    harness.hub.resume("c1");
    assert!(ready_paths(&harness.advance(READY_AFTER_MS)).is_empty());
    assert_eq!(harness.lister.calls(), listed);
}

// JS: watcher states › removes a stopped watcher from the list, closes chokidar and drops pending files
#[test]
fn stopping_unlists_the_watcher_closes_its_source_and_drops_pending_files() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);

    source.push(FsEvent::Created(movie()));
    harness.advance(10);
    harness.hub.stop("c1");
    let outputs = harness.advance(READY_AFTER_MS);

    assert_eq!(source.closed(), 1);
    assert!(ready_paths(&outputs).is_empty());
    assert!(harness.hub.states().is_empty());
    assert_eq!(harness.hub.next_deadline(), None);
}

// JS: watcher states › treats stopping or pausing an unknown connection as a no-op
#[test]
fn stopping_or_pausing_an_unknown_connection_is_a_no_op() {
    let mut harness = Harness::new();
    harness.hub.stop("nope");
    harness.hub.pause("nope");
    harness.hub.resume("nope");
    assert!(harness.hub.states().is_empty());
}

// JS: watcher states › stops every watcher at once
#[test]
fn stops_every_watcher_at_once() {
    let mut harness = Harness::new();
    let (first, _) = harness.start("c1", &root());
    let (second, _) = harness.start("c2", &music());

    harness.hub.stop_all();

    assert_eq!((first.closed(), second.closed()), (1, 1));
    assert!(harness.hub.states().is_empty());
}

// JS: watcher states › restarting a connection replaces its watcher: the old one is closed and its pending files dropped
#[test]
fn restarting_a_connection_replaces_its_watcher() {
    let mut harness = Harness::new();
    let (old, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);

    old.push(FsEvent::Created(movie()));
    harness.advance(10);
    let (new, _) = harness.start("c1", &music());
    let outputs = harness.advance(READY_AFTER_MS);

    assert_eq!(old.closed(), 1);
    assert_eq!(new.opened(), vec![music()]);
    assert!(ready_paths(&outputs).is_empty());
    assert_eq!(
        states_to_json(&harness.hub.states()),
        json!({ "c1": watching_json(&music().to_string_lossy()) })
    );
}

// JS: watcher states › runs one independent watcher per connection
#[test]
fn runs_one_independent_watcher_per_connection() {
    let mut harness = Harness::new();
    let (first, _) = harness.start("c1", &root());
    let (second, _) = harness.start("c2", &music());
    let song = music().join("song.flac");
    harness.probe.set(&movie(), 1);
    harness.probe.set(&song, 2);

    first.push(FsEvent::Created(movie()));
    second.push(FsEvent::Created(song.clone()));
    let mut reported = ready(&harness.advance(READY_AFTER_MS));
    reported.sort();
    assert_eq!(reported, vec![("c1".to_string(), movie(), false), ("c2".to_string(), song, false)]);

    harness.hub.stop("c2");
    assert_eq!(first.closed(), 0);
    assert_eq!(second.closed(), 1);
    assert_eq!(harness.hub.states().keys().cloned().collect::<Vec<_>>(), vec!["c1".to_string()]);
}

// ---------------------------------------------------------------------------
// Scan resource (JS: remote checker held during the initial scan)
// ---------------------------------------------------------------------------

fn resource(fail: bool) -> (Box<CountingResource>, Arc<AtomicUsize>) {
    let closes = Arc::new(AtomicUsize::new(0));
    (Box::new(CountingResource { closes: closes.clone(), fail }), closes)
}

// JS: remote checker held during the initial scan › closes the registered checker when the watcher stops
#[test]
fn closes_the_attached_resource_when_the_watcher_stops() {
    let mut harness = Harness::new();
    harness.start("c1", &root());
    let (attached, closes) = resource(false);
    harness.hub.attach_scan_resource("c1", attached);

    harness.hub.stop("c1");
    assert_eq!(closes.load(Ordering::SeqCst), 1);
}

// JS: remote checker held during the initial scan › ignores a checker whose close throws
#[test]
fn ignores_a_resource_whose_close_fails() {
    let mut harness = Harness::new();
    harness.start("c1", &root());
    let (attached, closes) = resource(true);
    harness.hub.attach_scan_resource("c1", attached);

    harness.hub.stop("c1");
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    assert!(harness.hub.states().is_empty());
}

// JS: remote checker held during the initial scan › ignores a checker registered for an unknown connection
#[test]
fn ignores_a_resource_for_an_unknown_connection() {
    let mut harness = Harness::new();
    let (attached, _closes) = resource(false);
    harness.hub.attach_scan_resource("nope", attached);
    assert!(harness.hub.states().is_empty());
}

// Attaching a second resource closes the first; restarting closes the current one.
#[test]
fn replacing_or_restarting_closes_the_earlier_resource() {
    let mut harness = Harness::new();
    harness.start("c1", &root());
    let (first, first_closes) = resource(false);
    let (second, second_closes) = resource(false);
    harness.hub.attach_scan_resource("c1", first);
    harness.hub.attach_scan_resource("c1", second);
    assert_eq!(first_closes.load(Ordering::SeqCst), 1);

    harness.start("c1", &root());
    assert_eq!(second_closes.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// Rename and delete events
// ---------------------------------------------------------------------------

// A pending file renamed before it is reported comes out under its new name only.
#[test]
fn a_pending_file_renamed_is_reported_under_its_new_name_only() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let before = root().join("draft.mkv");
    let after = root().join("final.mkv");
    harness.probe.set(&before, 1);
    harness.probe.set(&after, 1);

    source.push(FsEvent::Created(before.clone()));
    harness.advance(DEBOUNCE_MS + POLL_MS);
    source.push(FsEvent::Renamed { from: before.clone(), to: after.clone() });
    let outputs = harness.advance(READY_AFTER_MS + 5000);

    assert_eq!(ready(&outputs), vec![("c1".to_string(), after, false)]);
    assert!(outputs.contains(&HubOutput::Deleted { connection_id: "c1".to_string(), path: before }));
}

// A download finishing by rename (`.part` to its real name) is reported.
#[test]
fn a_download_renamed_from_part_to_its_final_name_is_reported() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let partial = root().join("movie.mkv.part");
    harness.probe.set(&partial, 1);
    harness.probe.set(&movie(), 1);

    source.push(FsEvent::Created(partial.clone()));
    harness.advance(5000);
    source.push(FsEvent::Renamed { from: partial, to: movie() });
    assert_eq!(ready(&harness.advance(READY_AFTER_MS)), vec![("c1".to_string(), movie(), false)]);
}

// A file renamed to an ignored name is dropped.
#[test]
fn a_file_renamed_to_an_ignored_name_is_not_reported() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    let hidden = root().join(".movie.mkv");
    harness.probe.set(&movie(), 1);
    harness.probe.set(&hidden, 1);

    source.push(FsEvent::Created(movie()));
    harness.advance(100);
    source.push(FsEvent::Renamed { from: movie(), to: hidden });
    assert!(ready_paths(&harness.advance(READY_AFTER_MS + 5000)).is_empty());
}

// A folder moved into the tree is walked and its files reported as live.
#[test]
fn a_folder_created_with_files_is_walked_and_its_files_reported() {
    let mut harness = Harness::new();
    let album = root().join("Album");
    harness.lister.set(&album, vec![file("01.flac"), file("02.flac"), dir("Scans"), file("x.tmp")]);
    harness.lister.set(&album.join("Scans"), vec![file("cover.jpg")]);
    for path in [album.join("01.flac"), album.join("02.flac"), album.join("Scans").join("cover.jpg")] {
        harness.probe.set(&path, 1);
    }
    let (source, _) = harness.start("c1", &root());

    source.push(FsEvent::DirCreated(album.clone()));
    let outputs = harness.advance(READY_AFTER_MS);

    let reported: HashSet<(String, PathBuf, bool)> = ready(&outputs).into_iter().collect();
    assert_eq!(
        reported,
        HashSet::from([
            ("c1".to_string(), album.join("01.flac"), false),
            ("c1".to_string(), album.join("02.flac"), false),
            ("c1".to_string(), album.join("Scans").join("cover.jpg"), false),
        ])
    );
}

// A folder renamed inside the tree: pending files under the old name are
// dropped and the folder is walked under its new name.
#[test]
fn a_renamed_folder_drops_its_old_paths_and_is_walked_under_the_new_name() {
    let mut harness = Harness::new();
    let old = root().join("Season 1");
    let new = root().join("Season One");
    harness.lister.set(&new, vec![file("e01.mkv")]);
    harness.probe.set(&old.join("e01.mkv"), 1);
    harness.probe.set(&new.join("e01.mkv"), 1);
    let (source, _) = harness.start("c1", &root());

    source.push(FsEvent::Created(old.join("e01.mkv")));
    harness.advance(100);
    source.push(FsEvent::DirRenamed { from: old.clone(), to: new.clone() });
    let outputs = harness.advance(READY_AFTER_MS + 5000);

    assert_eq!(ready_paths(&outputs), vec![new.join("e01.mkv")]);
    assert!(outputs.contains(&HubOutput::DirDeleted { connection_id: "c1".to_string(), path: old }));
}

// Deleting a folder drops every pending file under it.
#[test]
fn deleting_a_folder_drops_every_pending_file_under_it() {
    let mut harness = Harness::new();
    let season = root().join("Season 1");
    let (source, _) = harness.start("c1", &root());
    for name in ["e01.mkv", "e02.mkv"] {
        harness.probe.set(&season.join(name), 1);
        source.push(FsEvent::Created(season.join(name)));
    }
    harness.probe.set(&movie(), 1);
    source.push(FsEvent::Created(movie()));
    harness.advance(100);

    source.push(FsEvent::DirRemoved(season));
    assert_eq!(ready_paths(&harness.advance(READY_AFTER_MS + 5000)), vec![movie()]);
}

// Deleting a file that was already reported only reports the delete.
#[test]
fn deleting_a_reported_file_only_reports_the_delete() {
    let mut harness = Harness::new();
    let (source, _) = harness.start("c1", &root());
    harness.probe.set(&movie(), 1);
    source.push(FsEvent::Created(movie()));
    harness.advance(READY_AFTER_MS);

    harness.probe.remove(&movie());
    source.push(FsEvent::Removed(movie()));
    let outputs = harness.advance(READY_AFTER_MS);

    assert_eq!(outputs.iter().filter(|output| !matches!(output, HubOutput::StatusChanged)).cloned().collect::<Vec<_>>(),
        vec![HubOutput::Deleted { connection_id: "c1".to_string(), path: movie() }]);
}
