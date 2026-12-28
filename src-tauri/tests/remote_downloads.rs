//! Acceptance tests for downloads as background jobs, mirroring
//! `electron/downloads.test.js`, plus the `downloads:start` argument checks,
//! the snapshot payload shape, dismiss, and a folder holding names that would
//! escape the chosen destination on Windows.

mod remote_common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use remote_common::*;
use serde_json::{json, Value};
use winraid_lib::remote::downloads::{
    download_label, parse_download_request, DownloadItem, DownloadManager, DownloadSnapshot, DownloadState,
    SessionProvider,
};

struct FakeProvider {
    nas: Option<Arc<FakeNas>>,
    touched: Mutex<Vec<String>>,
}

impl SessionProvider for FakeProvider {
    type Session = FakeNas;

    async fn session(&self, _connection_id: &str) -> Option<Arc<FakeNas>> {
        self.nas.clone()
    }

    fn touch(&self, connection_id: &str) {
        self.touched.lock().unwrap().push(connection_id.to_string());
    }
}

struct Harness {
    manager: DownloadManager<FakeProvider>,
    provider: Arc<FakeProvider>,
    updates: Arc<Mutex<Vec<DownloadSnapshot>>>,
    finished: Arc<Mutex<Vec<DownloadSnapshot>>>,
}

impl Harness {
    fn new(nas: Option<Arc<FakeNas>>) -> Harness {
        let provider = Arc::new(FakeProvider { nas, touched: Mutex::new(Vec::new()) });
        let updates = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Mutex::new(Vec::new()));
        let update_sink = updates.clone();
        let finish_sink = finished.clone();
        let manager = DownloadManager::new(
            provider.clone(),
            Arc::new(move |snapshot: DownloadSnapshot| update_sink.lock().unwrap().push(snapshot)),
            Arc::new(move |snapshot: DownloadSnapshot| finish_sink.lock().unwrap().push(snapshot)),
            Duration::ZERO,
        );
        Harness { manager, provider, updates, finished }
    }

    fn updates_for(&self, id: &str) -> Vec<DownloadSnapshot> {
        self.updates.lock().unwrap().iter().filter(|snapshot| snapshot.id == id).cloned().collect()
    }

    async fn when_finished(&self, id: &str) -> DownloadSnapshot {
        wait_until(|| self.updates_for(id).last().is_some_and(|snapshot| snapshot.state.is_finished())).await;
        self.updates_for(id).last().cloned().unwrap()
    }
}

fn file_item(remote: &str, local: &Path) -> DownloadItem {
    DownloadItem { remote_path: remote.into(), local_path: local.to_path_buf(), is_dir: false }
}

fn dir_item(remote: &str, local: &Path) -> DownloadItem {
    DownloadItem { remote_path: remote.into(), local_path: local.to_path_buf(), is_dir: true }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{} unreadable: {error}", path.display()))
}

fn dest(path: &Path) -> String {
    path.display().to_string()
}

// 'downloads a single file in the background and reports byte totals'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_a_single_file_in_the_background_and_reports_byte_totals() {
    let nas = FakeNas::new();
    nas.file("/media/manual.pdf", "0123456789");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let local_path = local_root.path().join("manual.pdf");

    let id = harness.manager.start("atlas", vec![file_item("/media/manual.pdf", &local_path)], &dest(&local_path));
    assert!(!id.is_empty());

    let last = harness.when_finished(&id).await;
    assert_eq!(last.state, DownloadState::Done);
    assert_eq!(last.label, "manual.pdf");
    assert_eq!(last.destination, dest(&local_path));
    assert_eq!((last.files_done, last.files_total, last.bytes_done, last.bytes_total), (1, 1, 10, 10));
    assert!(harness
        .updates_for(&id)
        .iter()
        .any(|snapshot| snapshot.state == DownloadState::Running && snapshot.bytes_done > 0 && snapshot.bytes_done < 10));
    assert_eq!(read(&local_path), "0123456789");
}

// 'walks a folder first so the totals cover every file'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn walks_a_folder_first_so_the_totals_cover_every_file() {
    let nas = FakeNas::new();
    nas.file("/media/photos/a.jpg", "aaaa").file("/media/photos/trip/b.jpg", "bbbbbb");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();

    let id = harness.manager.start("atlas", vec![dir_item("/media/photos", local_root.path())], &dest(&local_root.path().join("photos")));
    let last = harness.when_finished(&id).await;

    let first_running = harness.updates_for(&id).into_iter().find(|snapshot| snapshot.state == DownloadState::Running).unwrap();
    assert_eq!((first_running.files_total, first_running.bytes_total), (2, 10));
    assert_eq!((last.state, last.label.as_str(), last.files_done, last.bytes_done), (DownloadState::Done, "photos", 2, 10));
    assert_eq!(read(&local_root.path().join("photos").join("a.jpg")), "aaaa");
    assert_eq!(read(&local_root.path().join("photos").join("trip").join("b.jpg")), "bbbbbb");
}

// 'runs several selected entries as one job'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_several_selected_entries_as_one_job() {
    let nas = FakeNas::new();
    nas.file("/media/x.txt", "xx").file("/media/docs/y.txt", "yyy");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();

    let id = harness.manager.start(
        "atlas",
        vec![file_item("/media/x.txt", &local_root.path().join("x.txt")), dir_item("/media/docs", local_root.path())],
        &dest(local_root.path()),
    );
    let last = harness.when_finished(&id).await;

    assert_eq!((last.state, last.label.as_str(), last.files_total, last.bytes_total), (DownloadState::Done, "2 items", 2, 5));
    assert_eq!(read(&local_root.path().join("docs").join("y.txt")), "yyy");
}

// 'cancels mid-file: removes the partial file, keeps finished ones, starts nothing else'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_mid_file_removing_the_partial_file_and_keeping_finished_ones() {
    let nas = FakeNas::new();
    nas.file("/media/set/1.bin", "1111").file("/media/set/2.bin", "22222222").file("/media/set/3.bin", "3333");
    let gate = nas.gate_download("/media/set/2.bin");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();

    let id = harness.manager.start("atlas", vec![dir_item("/media/set", local_root.path())], &dest(&local_root.path().join("set")));
    wait_until(|| {
        harness
            .updates_for(&id)
            .iter()
            .any(|snapshot| snapshot.current_file.as_deref() == Some("2.bin") && snapshot.bytes_done > 4)
    })
    .await;
    assert!(harness.manager.cancel(&id));
    gate.notify_one();
    let last = harness.when_finished(&id).await;

    assert_eq!((last.state, last.files_done), (DownloadState::Canceled, 1));
    let set = local_root.path().join("set");
    assert_eq!(read(&set.join("1.bin")), "1111");
    assert!(!set.join("2.bin").exists(), "the partial file must be removed");
    assert!(!set.join("3.bin").exists(), "nothing further may start");
}

// 'reports a failed transfer with its reason and removes the partial file'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_a_failed_transfer_with_its_reason_and_removes_the_partial_file() {
    let nas = FakeNas::new();
    nas.file("/media/big.iso", "0123456789").fail(Op::DownloadMidway, "/media/big.iso", channel_lost("Connection lost"));
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let local_path = local_root.path().join("big.iso");

    let id = harness.manager.start("atlas", vec![file_item("/media/big.iso", &local_path)], &dest(&local_path));
    let last = harness.when_finished(&id).await;

    assert_eq!(last.state, DownloadState::Failed);
    assert_eq!(last.error.as_deref(), Some("Connection lost"));
    assert!(!local_path.exists());
}

// 'fails cleanly when the connection is unavailable'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_cleanly_when_the_connection_is_unavailable() {
    let harness = Harness::new(None);
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/a", &local_root.path().join("a"))], &dest(local_root.path()));
    let last = harness.when_finished(&id).await;
    assert_eq!(last.state, DownloadState::Failed);
    assert_eq!(last.error.as_deref(), Some("Connection unavailable"));
}

// 'keeps the connection alive while bytes are flowing'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keeps_the_connection_alive_while_bytes_are_flowing() {
    let nas = FakeNas::new();
    nas.file("/media/a.bin", "abcdefgh");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/a.bin", &local_root.path().join("a.bin"))], &dest(local_root.path()));
    harness.when_finished(&id).await;
    let touched = harness.provider.touched.lock().unwrap().clone();
    assert!(touched.len() >= 2, "{touched:?}");
    assert!(touched.iter().all(|connection| connection == "atlas"));
}

// 'lists the jobs it knows about, and cancel of an unknown id is a no-op'
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_the_jobs_it_knows_about_and_cancel_of_an_unknown_id_is_a_no_op() {
    let nas = FakeNas::new();
    nas.file("/media/a.txt", "a");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/a.txt", &local_root.path().join("a.txt"))], &dest(local_root.path()));
    harness.when_finished(&id).await;
    assert!(harness.manager.list().iter().any(|job| job.id == id));
    assert!(!harness.manager.cancel("nope"));
}

// ---------------------------------------------------------------------------
// Beyond the vitest suite
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_starts_as_preparing_and_reports_its_end_once() {
    let nas = FakeNas::new();
    nas.file("/media/a.txt", "abc");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/a.txt", &local_root.path().join("a.txt"))], &dest(local_root.path()));
    let last = harness.when_finished(&id).await;

    let first = harness.updates_for(&id)[0].clone();
    assert_eq!(first.state, DownloadState::Preparing);
    assert_eq!((first.files_total, first.bytes_total, first.current_file.clone()), (0, 0, None));
    assert_eq!(last.current_file, None);
    wait_until(|| !harness.finished.lock().unwrap().is_empty()).await;
    let finished = harness.finished.lock().unwrap().clone();
    assert_eq!(finished, vec![last]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finished_jobs_stay_listed_until_dismissed() {
    let nas = FakeNas::new();
    nas.file("/media/a.txt", "a");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/a.txt", &local_root.path().join("a.txt"))], &dest(local_root.path()));
    harness.when_finished(&id).await;

    assert!(!harness.manager.cancel(&id), "a finished job cannot be canceled");
    assert!(harness.manager.dismiss(&id));
    assert!(harness.manager.list().iter().all(|job| job.id != id));
    assert!(!harness.manager.dismiss(&id));
    assert!(!harness.manager.dismiss("nope"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_job_cannot_be_dismissed() {
    let nas = FakeNas::new();
    nas.file("/media/slow.bin", "12345678");
    let gate = nas.gate_download("/media/slow.bin");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/slow.bin", &local_root.path().join("slow.bin"))], &dest(local_root.path()));
    wait_until(|| harness.updates_for(&id).iter().any(|snapshot| snapshot.bytes_done > 0)).await;

    assert!(!harness.manager.dismiss(&id));
    gate.notify_one();
    assert_eq!(harness.when_finished(&id).await.state, DownloadState::Done);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_remote_file_fails_the_job_with_the_server_message() {
    let nas = FakeNas::new();
    nas.dir("/media");
    let harness = Harness::new(Some(nas));
    let local_root = tempfile::tempdir().unwrap();
    let id = harness.manager.start("atlas", vec![file_item("/media/gone.txt", &local_root.path().join("gone.txt"))], &dest(local_root.path()));
    let last = harness.when_finished(&id).await;
    assert_eq!((last.state, last.error.as_deref()), (DownloadState::Failed, Some("No such file")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_names_that_would_leave_the_destination_are_left_out() {
    let nas = FakeNas::new();
    nas.file("/media/set/ok.txt", "ok");
    nas.file("/media/set/..\\..\\evil.txt", "evil");
    nas.file("/media/set/C:evil.txt", "evil");
    nas.file("/media/set/sub\\..\\..\\..\\evil2.txt", "evil");
    let harness = Harness::new(Some(nas));
    let sandbox = tempfile::tempdir().unwrap();
    let local_root = sandbox.path().join("downloads");
    std::fs::create_dir_all(&local_root).unwrap();

    let id = harness.manager.start("atlas", vec![dir_item("/media/set", &local_root)], &dest(&local_root.join("set")));
    let last = harness.when_finished(&id).await;

    assert_eq!((last.state, last.files_total, last.files_done, last.bytes_total), (DownloadState::Done, 1, 1, 2));
    assert_eq!(read(&local_root.join("set").join("ok.txt")), "ok");
    let mut everything: Vec<PathBuf> = Vec::new();
    let mut pending = vec![sandbox.path().to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path.clone());
            }
            everything.push(path);
        }
    }
    everything.sort();
    assert_eq!(everything, vec![local_root.clone(), local_root.join("set"), local_root.join("set").join("ok.txt")]);
}

#[test]
fn a_snapshot_serialises_to_the_renderer_shape() {
    let snapshot = DownloadSnapshot {
        id: "job-1".into(),
        connection_id: "atlas".into(),
        label: "photos".into(),
        destination: "D:\\Downloads\\photos".into(),
        state: DownloadState::Running,
        files_done: 1,
        files_total: 2,
        bytes_done: 4,
        bytes_total: 10,
        current_file: Some("b.jpg".into()),
        error: None,
    };
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap(),
        json!({
            "id": "job-1", "connectionId": "atlas", "label": "photos", "destination": "D:\\Downloads\\photos",
            "state": "running", "filesDone": 1, "filesTotal": 2, "bytesDone": 4, "bytesTotal": 10,
            "currentFile": "b.jpg", "error": null
        })
    );
    for (state, text) in [
        (DownloadState::Preparing, "preparing"),
        (DownloadState::Done, "done"),
        (DownloadState::Failed, "failed"),
        (DownloadState::Canceled, "canceled"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), json!(text));
    }
}

#[test]
fn only_done_failed_and_canceled_are_finished() {
    assert!(!DownloadState::Preparing.is_finished());
    assert!(!DownloadState::Running.is_finished());
    assert!(DownloadState::Done.is_finished());
    assert!(DownloadState::Failed.is_finished());
    assert!(DownloadState::Canceled.is_finished());
}

#[test]
fn a_job_is_labelled_after_its_one_item_or_its_count() {
    let local = Path::new("C:\\Downloads");
    assert_eq!(download_label(&[file_item("/media/manual.pdf", local)]), "manual.pdf");
    assert_eq!(download_label(&[dir_item("/media/photos", local)]), "photos");
    assert_eq!(download_label(&[file_item("/a", local), file_item("/b", local), dir_item("/c", local)]), "3 items");
}

#[test]
fn download_requests_are_checked_like_the_handler() {
    let items = json!([{ "remotePath": "/media/a.txt", "localPath": "C:\\Downloads\\a.txt" }, { "remotePath": "/media/docs", "localPath": "C:\\Downloads", "isDir": true }]);
    let (connection, parsed, destination) = parse_download_request(&json!("atlas"), &items, &json!("C:\\Downloads")).unwrap();
    assert_eq!(connection, "atlas");
    assert_eq!(destination, "C:\\Downloads");
    assert_eq!(
        parsed,
        vec![
            DownloadItem { remote_path: "/media/a.txt".into(), local_path: PathBuf::from("C:\\Downloads\\a.txt"), is_dir: false },
            DownloadItem { remote_path: "/media/docs".into(), local_path: PathBuf::from("C:\\Downloads"), is_dir: true },
        ]
    );

    let good_items = json!([{ "remotePath": "/media/a.txt", "localPath": "C:\\a.txt" }]);
    let cases: Vec<(Value, Value, Value, &str)> = vec![
        (json!(""), good_items.clone(), json!("C:\\"), "Invalid connectionId"),
        (json!("  "), good_items.clone(), json!("C:\\"), "Invalid connectionId"),
        (json!(7), good_items.clone(), json!("C:\\"), "Invalid connectionId"),
        (json!("atlas"), json!([]), json!("C:\\"), "Nothing to download"),
        (json!("atlas"), json!("nope"), json!("C:\\"), "Nothing to download"),
        (json!("atlas"), json!([{ "remotePath": "/media/../etc", "localPath": "C:\\a" }]), json!("C:\\"), "Invalid remote path"),
        (json!("atlas"), json!([{ "remotePath": "media/a", "localPath": "C:\\a" }]), json!("C:\\"), "Invalid remote path"),
        (json!("atlas"), json!([{ "localPath": "C:\\a" }]), json!("C:\\"), "Invalid remote path"),
        (json!("atlas"), json!([{ "remotePath": "/media/a", "localPath": "" }]), json!("C:\\"), "Invalid local path"),
        (json!("atlas"), json!([{ "remotePath": "/media/a" }]), json!("C:\\"), "Invalid local path"),
        (json!("atlas"), good_items.clone(), json!(""), "Invalid destination"),
        (json!("atlas"), good_items, Value::Null, "Invalid destination"),
    ];
    for (connection, items, destination, message) in cases {
        assert_eq!(
            parse_download_request(&connection, &items, &destination).unwrap_err(),
            message,
            "{connection} {items} {destination}"
        );
    }
}
