//! Acceptance tests for the media scan behind Play, mirroring the
//! `remote:media-scan` / `remote:media-cancel` handlers in `electron/main.js`
//! (the walk itself is covered in `remote_sftp_helpers.rs`). The Electron
//! handler emitted `media:done` after a cancel and flushed more files after an
//! abort; both are pinned here as the intended behaviour instead.

mod remote_common;

use std::sync::Mutex;

use remote_common::*;
use serde_json::json;
use winraid_lib::media::scan::{MediaScans, ScanEvent};
use winraid_lib::remote::sftp_helpers::{MediaFile, MediaKind};
use winraid_lib::remote::SessionErrorKind;

fn clock() -> u64 {
    1_000
}

fn library() -> std::sync::Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.dir("/media")
        .dir("/media/shows")
        .file_with("/media/a.mp4", b"1234", 1_700_000_001)
        .file_with("/media/b.jpg", b"12", 1_700_000_002)
        .file_with("/media/notes.txt", b"hi", 1_700_000_003)
        .file_with("/media/shows/c.mkv", b"123456", 1_700_000_004)
        .file_with("/media/.hidden.mp4", b"x", 1_700_000_005);
    nas
}

async fn scan(scans: &MediaScans, nas: Option<&FakeNas>, connection: &str, root: &str, recursive: Option<bool>) -> (serde_json::Value, Vec<ScanEvent>) {
    let events = Mutex::new(Vec::new());
    let mut emit = |event: ScanEvent| events.lock().unwrap().push(event);
    let reply = scans.scan(connection, nas, root, recursive, &clock, &mut emit).await;
    (reply, events.into_inner().unwrap())
}

fn found_paths(events: &[ScanEvent]) -> Vec<String> {
    let mut paths: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            ScanEvent::Found { files } => Some(files.iter().map(|file| file.path.clone())),
            _ => None,
        })
        .flatten()
        .collect();
    paths.sort();
    paths
}

fn done_count(events: &[ScanEvent]) -> usize {
    events.iter().filter(|event| matches!(event, ScanEvent::Done { .. })).count()
}

#[tokio::test]
async fn a_scan_streams_the_media_it_finds_and_ends_with_a_total() {
    let nas = library();
    let scans = MediaScans::new();
    let (reply, events) = scan(&scans, Some(&*nas), "conn1", "/media", None).await;

    assert_eq!(reply, json!({ "ok": true }));
    assert_eq!(found_paths(&events), ["/media/a.mp4", "/media/b.jpg", "/media/shows/c.mkv"]);
    assert_eq!(events.last(), Some(&ScanEvent::Done { total_matches: 3, duration_ms: 0 }));
    assert_eq!(done_count(&events), 1);
}

#[tokio::test]
async fn a_found_file_carries_its_path_size_mtime_and_kind() {
    let nas = library();
    let (_, events) = scan(&MediaScans::new(), Some(&*nas), "conn1", "/media", Some(false)).await;
    let files: Vec<MediaFile> = events.iter().filter_map(|event| if let ScanEvent::Found { files } = event { Some(files.clone()) } else { None }).flatten().collect();
    assert!(files.contains(&MediaFile { path: "/media/a.mp4".into(), size: 4, mtime: 1_700_000_001, kind: MediaKind::Video }));
    assert!(files.contains(&MediaFile { path: "/media/b.jpg".into(), size: 2, mtime: 1_700_000_002, kind: MediaKind::Image }));
}

#[tokio::test]
async fn a_scan_that_is_not_recursive_reads_only_the_root() {
    let nas = library();
    let (_, events) = scan(&MediaScans::new(), Some(&*nas), "conn1", "/media", Some(false)).await;
    assert_eq!(found_paths(&events), ["/media/a.mp4", "/media/b.jpg"]);
    assert_eq!(nas.calls_of("read_dir").len() + nas.calls_of("read_dir_batched").len(), 1);
}

#[tokio::test]
async fn an_empty_folder_is_done_with_nothing_found() {
    let nas = FakeNas::new();
    nas.dir("/empty");
    let (reply, events) = scan(&MediaScans::new(), Some(&*nas), "conn1", "/empty", None).await;
    assert_eq!(reply, json!({ "ok": true }));
    assert_eq!(events, vec![ScanEvent::Done { total_matches: 0, duration_ms: 0 }]);
}

#[tokio::test]
async fn the_duration_is_measured_with_the_clock_it_is_given() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let nas = library();
    let ticks = AtomicU64::new(5_000);
    let now = || ticks.fetch_add(250, Ordering::SeqCst);
    let events = Mutex::new(Vec::new());
    let mut emit = |event: ScanEvent| events.lock().unwrap().push(event);
    MediaScans::new().scan("conn1", Some(&*nas), "/media", None, &now, &mut emit).await;

    let events = events.into_inner().unwrap();
    match events.last() {
        Some(ScanEvent::Done { duration_ms, .. }) => assert!(*duration_ms >= 250 && duration_ms % 250 == 0, "{duration_ms}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_unreadable_folder_is_reported_and_the_scan_goes_on() {
    let nas = library();
    nas.fail(Op::ReadDir, "/media/shows", permission_denied());
    let (reply, events) = scan(&MediaScans::new(), Some(&*nas), "conn1", "/media", None).await;

    assert_eq!(reply, json!({ "ok": true }));
    assert!(events.iter().any(|event| matches!(event, ScanEvent::Error { path, code: Some(SessionErrorKind::PermissionDenied), .. } if path == "/media/shows")));
    assert_eq!(found_paths(&events), ["/media/a.mp4", "/media/b.jpg"]);
    assert_eq!(events.last(), Some(&ScanEvent::Done { total_matches: 2, duration_ms: 0 }));
}

#[tokio::test]
async fn a_root_that_does_not_exist_is_an_error_event_then_done() {
    let nas = FakeNas::new();
    let (reply, events) = scan(&MediaScans::new(), Some(&*nas), "conn1", "/gone", None).await;
    assert_eq!(reply, json!({ "ok": true }));
    assert!(events.iter().any(|event| matches!(event, ScanEvent::Error { path, code: Some(SessionErrorKind::NoSuchFile), .. } if path == "/gone")));
    assert_eq!(done_count(&events), 1);
}

#[tokio::test]
async fn a_scan_without_a_connection_says_so_and_emits_nothing() {
    let (reply, events) = scan(&MediaScans::new(), None::<&FakeNas>, "conn1", "/media", None).await;
    assert_eq!(reply, json!({ "ok": false, "error": "Connection unavailable" }));
    assert!(events.is_empty());
}

#[tokio::test]
async fn a_bad_connection_id_or_root_starts_nothing() {
    let nas = library();
    let scans = MediaScans::new();
    for connection in ["", "   "] {
        let (reply, events) = scan(&scans, Some(&*nas), connection, "/media", None).await;
        assert_eq!(reply, json!({ "ok": false, "error": "Invalid connectionId" }), "{connection:?}");
        assert!(events.is_empty());
    }
    for root in ["", "media", "/media/../x", "/media/a\nb"] {
        let (reply, events) = scan(&scans, Some(&*nas), "conn1", root, None).await;
        assert_eq!(reply, json!({ "ok": false, "error": "Invalid remote path" }), "{root:?}");
        assert!(events.is_empty());
    }
    assert!(nas.calls().is_empty(), "the NAS was never asked");
}

#[tokio::test]
async fn scanning_again_after_a_scan_ended_starts_fresh() {
    let nas = library();
    let scans = MediaScans::new();
    let (_, first) = scan(&scans, Some(&*nas), "conn1", "/media", None).await;
    let (_, second) = scan(&scans, Some(&*nas), "conn1", "/media", None).await;
    assert_eq!(found_paths(&first), found_paths(&second));
    assert_eq!(done_count(&second), 1);
}

#[tokio::test]
async fn a_cancel_stops_the_walk_but_still_ends_with_a_done() {
    let nas = FakeNas::new();
    nas.dir("/media");
    for index in 0..30 {
        let folder = format!("/media/f{index:02}");
        nas.dir(&folder).file(&format!("{folder}/clip.mp4"), b"x");
    }
    let scans = MediaScans::new();
    let events = Mutex::new(Vec::new());
    let mut emit = |event: ScanEvent| {
        let first_file = matches!(event, ScanEvent::Found { .. }) && events.lock().unwrap().is_empty();
        events.lock().unwrap().push(event);
        if first_file {
            assert_eq!(scans.cancel("conn1"), json!({ "ok": true }));
        }
    };
    let reply = scans.scan("conn1", Some(&*nas), "/media", None, &clock, &mut emit).await;
    let events = events.into_inner().unwrap();

    assert_eq!(reply, json!({ "ok": true }));
    let found = found_paths(&events).len();
    assert!((1..30).contains(&found), "the walk stopped early: {found} of 30");
    match events.last() {
        Some(ScanEvent::Done { total_matches, .. }) => assert_eq!(*total_matches, found),
        other => panic!("a canceled scan still ends with done: {other:?}"),
    }
}

#[test]
fn canceling_when_nothing_runs_is_fine_and_a_blank_id_is_not() {
    let scans = MediaScans::new();
    assert_eq!(scans.cancel("conn1"), json!({ "ok": true }));
    assert_eq!(scans.cancel(""), json!({ "ok": false }));
    assert_eq!(scans.cancel("  "), json!({ "ok": false }));
}

// ---------------------------------------------------------------------------
// The events the renderer receives
// ---------------------------------------------------------------------------

#[test]
fn found_files_go_out_on_media_found() {
    let event = ScanEvent::Found { files: vec![MediaFile { path: "/m/a.mp4".into(), size: 4, mtime: 9, kind: MediaKind::Video }] };
    assert_eq!(event.to_event(), ("media:found", json!({ "files": [{ "path": "/m/a.mp4", "size": 4, "mtime": 9, "type": "video" }] })));
}

#[test]
fn done_goes_out_on_media_done() {
    let event = ScanEvent::Done { total_matches: 12, duration_ms: 340 };
    assert_eq!(event.to_event(), ("media:done", json!({ "totalMatches": 12, "durationMs": 340 })));
}

#[test]
fn an_error_carries_the_sftp_status_number_of_its_kind() {
    let error = |code| ScanEvent::Error { path: "/m/x".into(), code, msg: "boom".into() }.to_event();
    assert_eq!(error(Some(SessionErrorKind::NoSuchFile)), ("media:error", json!({ "path": "/m/x", "code": 2, "msg": "boom" })));
    assert_eq!(error(Some(SessionErrorKind::PermissionDenied)).1["code"], json!(3));
    assert_eq!(error(Some(SessionErrorKind::Failure)).1["code"], json!(4));
    assert_eq!(error(Some(SessionErrorKind::ChannelLost)).1["code"], json!(null));
    assert_eq!(error(None).1["code"], json!(null));
}
