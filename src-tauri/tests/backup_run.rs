//! Acceptance tests for a backup run against the in-memory NAS, mirroring the
//! `backup:run` handler of `electron/main.js`: what is downloaded where, the
//! incremental skip, the stats and `backup:progress` events, and every way a
//! run can go wrong without stopping (a folder that cannot be read, a file
//! that fails, a destination in the way) or refuse to start (a bad
//! destination, no connection). Cancel is in `backup_cancel.rs`.

mod engine_support;
mod remote_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use engine_support::*;
use remote_common::{channel_lost, permission_denied, FakeNas, Op};
use serde_json::{json, Value};
use winraid_lib::backup::engine::{BackupEngine, ConnectFailure};
use winraid_lib::backup::plan::{BackupOutcome, BackupStats, FileStatus, OUTSIDE_DESTINATION};

const MTIME: u64 = 1_700_000_000;
const PHOTOS: &str = "/mnt/user/media/Photos";
const DOCS: &str = "/mnt/user/media/Docs";

struct Rig {
    nas: Arc<FakeNas>,
    connector: Arc<NasConnector>,
    progress: Arc<Progress>,
    logs: Arc<Logs>,
    engine: Arc<BackupEngine<NasConnector>>,
    home: tempfile::TempDir,
    dest: PathBuf,
}

fn rig_with(connector: Arc<NasConnector>) -> Rig {
    let home = tempfile::tempdir().expect("temp home");
    let dest = home.path().join("Backups").join("nas");
    let (progress, logs) = (Progress::new(), Logs::new());
    let engine = Arc::new(BackupEngine::new(connector.clone(), progress.sink(), home.path().to_path_buf(), logs.log_fn()));
    Rig { nas: connector.nas.clone(), connector, progress, logs, engine, home, dest }
}

fn rig(nas: Arc<FakeNas>) -> Rig {
    rig_with(NasConnector::new(nas))
}

impl Rig {
    fn config(&self, sources: &[&str]) -> Value {
        json!({ "sources": sources, "localDest": self.dest.to_string_lossy(), "connectionId": "c1" })
    }

    async fn run(&self, sources: &[&str]) -> BackupStats {
        match self.engine.run(&self.config(sources)).await {
            BackupOutcome::Finished(stats) => stats,
            BackupOutcome::Refused(reason) => panic!("run refused: {reason}"),
        }
    }

    fn local(&self, relative: &str) -> PathBuf {
        relative.split('/').fold(self.dest.clone(), |path, part| path.join(part))
    }
}

fn media_nas() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.file_with("/mnt/user/media/Photos/2024/a.jpg", vec![1u8; 1000], MTIME);
    nas.file_with("/mnt/user/media/Photos/2024/b.jpg", vec![2u8; 2000], MTIME);
    nas.file_with("/mnt/user/media/Photos/cover.jpg", vec![3u8; 500], MTIME);
    nas.file_with("/mnt/user/media/Photos/.DS_Store", vec![9u8; 10], MTIME);
    nas.file_with("/mnt/user/media/Photos/.hidden/x.jpg", vec![9u8; 10], MTIME);
    nas.file_with("/mnt/user/media/Docs/readme.txt", b"read me", MTIME);
    nas
}

fn local_mtime_secs(path: &Path) -> u64 {
    let modified = fs::metadata(path).expect("metadata").modified().expect("mtime");
    modified.duration_since(UNIX_EPOCH).expect("after epoch").as_secs()
}

fn set_local_mtime(path: &Path, secs: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).expect("open for times");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).expect("set mtime");
}

fn downloads(nas: &FakeNas) -> Vec<String> {
    nas.calls_of("download").into_iter().map(|call| call["download ".len()..].to_string()).collect()
}

fn folder_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let meta = entry.metadata().unwrap();
            total += if meta.is_dir() { folder_size(&entry.path()) } else { meta.len() };
        }
    }
    total
}

// ---- what a run downloads ----

#[tokio::test]
async fn a_source_is_mirrored_under_its_last_segment_with_its_content() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    assert_eq!(fs::read(rig.local("Photos/2024/a.jpg")).unwrap(), vec![1u8; 1000]);
    assert_eq!(fs::read(rig.local("Photos/2024/b.jpg")).unwrap(), vec![2u8; 2000]);
    assert_eq!(fs::read(rig.local("Photos/cover.jpg")).unwrap(), vec![3u8; 500]);
}

#[tokio::test]
async fn dot_names_are_skipped() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    assert!(!rig.local("Photos/.DS_Store").exists());
    assert!(!rig.local("Photos/.hidden").exists());
}

#[tokio::test]
async fn the_destination_folder_is_created_when_missing() {
    let rig = rig(media_nas());
    assert!(!rig.dest.exists());
    rig.run(&[DOCS]).await;
    assert_eq!(fs::read_to_string(rig.local("Docs/readme.txt")).unwrap(), "read me");
}

#[tokio::test]
async fn several_sources_are_pulled_in_order() {
    let rig = rig(media_nas());
    rig.run(&[DOCS, PHOTOS]).await;
    let order = downloads(&rig.nas);
    assert_eq!(order[0], "/mnt/user/media/Docs/readme.txt");
    assert_eq!(order.len(), 4);
    assert!(rig.local("Docs/readme.txt").exists() && rig.local("Photos/cover.jpg").exists());
}

#[tokio::test]
async fn the_stats_count_what_was_downloaded() {
    let rig = rig(media_nas());
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!((stats.files, stats.skipped, stats.bytes), (3, 0, 3500));
    assert!(stats.errors.is_empty());
}

#[tokio::test]
async fn total_bytes_is_everything_in_the_destination_not_just_this_run() {
    let rig = rig(media_nas());
    fs::create_dir_all(&rig.dest).unwrap();
    fs::write(rig.dest.join("older.bin"), vec![0u8; 700]).unwrap();
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!(stats.total_bytes, 3500 + 700);
    assert_eq!(stats.total_bytes, folder_size(&rig.dest));
}

#[tokio::test]
async fn the_remote_modification_time_is_kept_on_the_local_copy() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    assert_eq!(local_mtime_secs(&rig.local("Photos/2024/a.jpg")), MTIME);
}

#[tokio::test]
async fn an_empty_source_list_finishes_with_empty_stats_and_a_final_event() {
    let rig = rig(media_nas());
    let stats = rig.run(&[]).await;
    assert_eq!(stats, BackupStats::default());
    let events = rig.progress.all();
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].file.clone(), events[0].status), (None, None));
    assert!(downloads(&rig.nas).is_empty());
}

#[tokio::test]
async fn an_empty_source_folder_downloads_nothing_and_is_not_an_error() {
    let nas = FakeNas::new();
    nas.dir(PHOTOS);
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!((stats.files, stats.errors.len()), (0, 0));
}

// ---- progress events ----

#[tokio::test]
async fn each_file_reports_its_outcome_then_a_final_event_closes_the_run() {
    let rig = rig(media_nas());
    let stats = rig.run(&[PHOTOS]).await;

    let files = rig.progress.files();
    let reported: Vec<(String, Option<FileStatus>)> = files.iter().map(|event| (event.file.clone().unwrap(), event.status)).collect();
    assert_eq!(
        reported,
        [
            ("Photos/2024/a.jpg".to_string(), Some(FileStatus::Done)),
            ("Photos/2024/b.jpg".to_string(), Some(FileStatus::Done)),
            ("Photos/cover.jpg".to_string(), Some(FileStatus::Done)),
        ]
    );
    let running_totals: Vec<u64> = files.iter().map(|event| event.stats.files).collect();
    assert_eq!(running_totals, [1, 2, 3], "each event carries the stats as of that moment");

    let all = rig.progress.all();
    let last = all.last().unwrap();
    assert_eq!((last.file.clone(), last.status), (None, None));
    assert_eq!(last.stats, stats);
    assert!(last.stats.total_bytes > 0);
    assert_eq!(all.len(), 4);
}

#[tokio::test]
async fn the_event_payload_is_what_the_renderer_reads() {
    let rig = rig(media_nas());
    rig.run(&[DOCS]).await;
    let payload = rig.progress.files()[0].payload();
    assert_eq!(payload["file"], json!("Docs/readme.txt"));
    assert_eq!(payload["status"], json!("done"));
    assert_eq!(payload["stats"]["files"], json!(1));
    assert_eq!(payload["stats"]["bytes"], json!(7));
}

// ---- incremental ----

#[tokio::test]
async fn a_second_run_skips_everything_already_up_to_date() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    rig.nas.clear_calls();
    let second = rig.run(&[PHOTOS]).await;
    assert_eq!((second.files, second.skipped, second.bytes), (0, 3, 0));
    assert!(downloads(&rig.nas).is_empty(), "no transfer for an unchanged file");
    let statuses: Vec<Option<FileStatus>> = rig.progress.files().iter().skip(3).map(|event| event.status).collect();
    assert_eq!(statuses, [Some(FileStatus::Skipped); 3]);
}

#[tokio::test]
async fn a_file_whose_size_changed_is_downloaded_again() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    rig.nas.file_with("/mnt/user/media/Photos/cover.jpg", vec![4u8; 650], MTIME);
    rig.nas.clear_calls();
    let second = rig.run(&[PHOTOS]).await;
    assert_eq!((second.files, second.skipped, second.bytes), (1, 2, 650));
    assert_eq!(downloads(&rig.nas), ["/mnt/user/media/Photos/cover.jpg"]);
    assert_eq!(fs::read(rig.local("Photos/cover.jpg")).unwrap(), vec![4u8; 650]);
}

#[tokio::test]
async fn a_file_with_a_newer_remote_time_is_downloaded_again() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    rig.nas.set_mtime("/mnt/user/media/Photos/cover.jpg", MTIME + 60);
    let second = rig.run(&[PHOTOS]).await;
    assert_eq!((second.files, second.skipped), (1, 2));
    assert_eq!(local_mtime_secs(&rig.local("Photos/cover.jpg")), MTIME + 60);
}

#[tokio::test]
async fn a_remote_time_one_second_off_is_still_up_to_date() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    rig.nas.set_mtime("/mnt/user/media/Photos/cover.jpg", MTIME + 1);
    let second = rig.run(&[PHOTOS]).await;
    assert_eq!((second.files, second.skipped), (0, 3));
}

#[tokio::test]
async fn a_local_copy_edited_afterwards_is_replaced() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    set_local_mtime(&rig.local("Photos/cover.jpg"), MTIME + 3600);
    let second = rig.run(&[PHOTOS]).await;
    assert_eq!((second.files, second.skipped), (1, 2));
    assert_eq!(local_mtime_secs(&rig.local("Photos/cover.jpg")), MTIME);
}

#[tokio::test]
async fn a_server_that_reports_no_mtime_is_compared_by_size_alone() {
    let nas = FakeNas::new();
    nas.file_with("/mnt/user/media/Docs/old.txt", b"no clock here", 0);
    let rig = rig(nas);
    rig.run(&[DOCS]).await;
    let second = rig.run(&[DOCS]).await;
    assert_eq!((second.files, second.skipped), (0, 1));
    rig.nas.file_with("/mnt/user/media/Docs/old.txt", b"no clock, longer", 0);
    let third = rig.run(&[DOCS]).await;
    assert_eq!((third.files, third.skipped), (1, 0));
}

// ---- failures that do not stop the run ----

#[tokio::test]
async fn a_source_that_cannot_be_read_is_recorded_and_the_next_source_still_runs() {
    let rig = rig(media_nas());
    let stats = rig.run(&["/mnt/user/media/Gone", DOCS]).await;
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].source.as_deref(), Some("/mnt/user/media/Gone"));
    assert_eq!(stats.errors[0].file, None);
    assert_eq!(stats.errors[0].error, "No such file");
    assert_eq!(stats.files, 1);
    assert!(rig.local("Docs/readme.txt").exists());

    let first = &rig.progress.all()[0];
    assert_eq!((first.file.clone(), first.status), (None, None), "the failed source is reported with a null file");
    assert_eq!(first.stats.errors.len(), 1);
}

#[tokio::test]
async fn a_folder_that_cannot_be_listed_fails_its_whole_source_and_downloads_none_of_it() {
    let nas = media_nas();
    nas.fail(Op::ReadDir, "/mnt/user/media/Photos/2024", permission_denied());
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS, DOCS]).await;
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].source.as_deref(), Some(PHOTOS));
    assert_eq!(stats.errors[0].error, "Permission denied");
    assert!(!rig.local("Photos").exists(), "nothing of that source is downloaded");
    assert_eq!(stats.files, 1, "the other source is unaffected");
}

#[tokio::test]
async fn a_tree_deeper_than_fifty_levels_fails_its_source() {
    let nas = FakeNas::new();
    let deep = format!("/deep{}", "/d".repeat(52));
    nas.dir(&deep);
    let rig = rig(nas);
    let stats = rig.run(&["/deep"]).await;
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].source.as_deref(), Some("/deep"));
    assert_eq!(stats.errors[0].error, "Directory tree too deep (max 50 levels)");
}

#[tokio::test]
async fn a_file_the_server_refuses_is_recorded_and_the_rest_still_download() {
    let nas = media_nas();
    nas.fail(Op::Download, "/mnt/user/media/Photos/2024/a.jpg", permission_denied());
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!((stats.files, stats.bytes), (2, 2500));
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].file.as_deref(), Some("Photos/2024/a.jpg"));
    assert_eq!(stats.errors[0].source, None);
    assert_eq!(stats.errors[0].error, "Permission denied");
    let first = &rig.progress.files()[0];
    assert_eq!((first.file.as_deref(), first.status), (Some("Photos/2024/a.jpg"), Some(FileStatus::Error)));
    assert!(rig.local("Photos/cover.jpg").exists());
}

#[tokio::test]
async fn a_connection_lost_mid_file_fails_that_file_and_the_run_goes_on() {
    let nas = media_nas();
    nas.fail(Op::DownloadMidway, "/mnt/user/media/Photos/2024/b.jpg", channel_lost("Connection lost"));
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].file.as_deref(), Some("Photos/2024/b.jpg"));
    assert_eq!(stats.errors[0].error, "Connection lost");
    assert_eq!(stats.files, 2);
    assert!(rig.logs.any_containing("error", &["Photos/2024/b.jpg", "Connection lost"]), "{:?}", rig.logs.all());
    // The half-written copy never passes for a finished one: its size is wrong.
    let partial = fs::metadata(rig.local("Photos/2024/b.jpg")).map(|meta| meta.len()).unwrap_or(0);
    assert!(partial < 2000);
}

#[tokio::test]
async fn names_that_would_escape_the_destination_are_recorded_and_never_written() {
    let nas = media_nas();
    nas.file_with("/mnt/user/media/Photos/C:evil.txt", b"x", MTIME);
    nas.file_with("/mnt/user/media/Photos/a\\..\\..\\evil.txt", b"x", MTIME);
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!(stats.files, 3, "the safe files are downloaded");
    let mut refused: Vec<(Option<String>, String)> = stats.errors.iter().map(|error| (error.file.clone(), error.error.clone())).collect();
    refused.sort();
    assert_eq!(
        refused,
        [
            (Some("Photos/C:evil.txt".to_string()), OUTSIDE_DESTINATION.to_string()),
            (Some("Photos/a\\..\\..\\evil.txt".to_string()), OUTSIDE_DESTINATION.to_string()),
        ]
    );
    assert!(!downloads(&rig.nas).iter().any(|path| path.contains("evil")), "never even requested");
    assert!(rig.progress.files().iter().all(|event| event.status != Some(FileStatus::Error)), "no event for a refused name");
    assert!(!rig.home.path().join("evil.txt").exists());
}

#[tokio::test]
async fn a_file_in_the_way_of_a_folder_fails_those_files_and_the_run_still_finishes() {
    let rig = rig(media_nas());
    fs::create_dir_all(&rig.dest).unwrap();
    fs::write(rig.dest.join("Photos"), b"i am a file, not a folder").unwrap();
    let outcome = rig.engine.run(&rig.config(&[PHOTOS, DOCS])).await;
    let BackupOutcome::Finished(stats) = outcome else { panic!("the run finishes") };
    assert_eq!(stats.errors.len(), 3, "every Photos file fails: {:?}", stats.errors);
    assert!(stats.errors.iter().all(|error| error.file.as_deref().is_some_and(|file| file.starts_with("Photos/"))));
    assert!(stats.errors.iter().all(|error| !error.error.is_empty()));
    assert_eq!(stats.files, 1, "Docs is unaffected");
    assert_eq!(fs::read(rig.dest.join("Photos")).unwrap(), b"i am a file, not a folder", "the blocker is not touched");
}

#[tokio::test]
async fn a_destination_that_is_itself_a_file_fails_each_file_without_destroying_it() {
    let rig = rig(media_nas());
    fs::create_dir_all(rig.dest.parent().unwrap()).unwrap();
    fs::write(&rig.dest, b"not a folder").unwrap();
    let stats = rig.run(&[DOCS]).await;
    assert_eq!((stats.files, stats.errors.len()), (0, 1));
    assert_eq!(fs::read(&rig.dest).unwrap(), b"not a folder");
}

#[tokio::test]
async fn a_failed_run_still_reports_the_stats_it_reached() {
    let nas = media_nas();
    nas.fail(Op::Download, "*", permission_denied());
    let rig = rig(nas);
    let stats = rig.run(&[PHOTOS]).await;
    assert_eq!((stats.files, stats.bytes, stats.errors.len()), (0, 0, 3));
    let all = rig.progress.all();
    assert_eq!(all.last().unwrap().stats, stats);
}

// ---- runs that do not start ----

fn assert_nothing_happened(rig: &Rig) {
    assert!(rig.connector.connects().is_empty(), "no connection is opened");
    assert!(rig.progress.all().is_empty(), "no progress is reported");
    assert!(!rig.dest.exists(), "nothing is created");
}

#[tokio::test]
async fn a_destination_outside_home_is_refused_before_anything_happens() {
    let rig = rig(media_nas());
    let elsewhere = tempfile::tempdir().unwrap();
    let config = json!({ "sources": [PHOTOS], "localDest": elsewhere.path().to_string_lossy(), "connectionId": "c1" });
    assert_eq!(rig.engine.run(&config).await, BackupOutcome::Refused("invalid destination".to_string()));
    assert!(rig.connector.connects().is_empty());
    assert!(rig.progress.all().is_empty());
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn the_home_folder_itself_is_refused() {
    let rig = rig(media_nas());
    let config = json!({ "sources": [PHOTOS], "localDest": rig.home.path().to_string_lossy(), "connectionId": "c1" });
    assert_eq!(rig.engine.run(&config).await, BackupOutcome::Refused("invalid destination".to_string()));
    assert!(rig.connector.connects().is_empty());
}

#[tokio::test]
async fn a_missing_connection_id_is_refused() {
    let rig = rig(media_nas());
    let config = json!({ "sources": [PHOTOS], "localDest": rig.dest.to_string_lossy() });
    assert_eq!(rig.engine.run(&config).await, BackupOutcome::Refused("connectionId is required.".to_string()));
    assert_nothing_happened(&rig);
}

#[tokio::test]
async fn a_connection_that_is_not_configured_is_refused_with_the_known_message() {
    let rig = rig_with(NasConnector::failing(media_nas(), ConnectFailure::NotConfigured));
    let outcome = rig.engine.run(&rig.config(&[PHOTOS])).await;
    assert_eq!(outcome, BackupOutcome::Refused("No active SFTP connection configured.".to_string()));
    assert_eq!(rig.connector.connects(), ["c1"]);
    assert!(rig.progress.all().is_empty());
}

#[tokio::test]
async fn a_key_that_cannot_be_read_keeps_its_own_message() {
    let rig = rig_with(NasConnector::failing(media_nas(), ConnectFailure::KeyRead("The private key file could not be read".into())));
    let outcome = rig.engine.run(&rig.config(&[PHOTOS])).await;
    assert_eq!(outcome, BackupOutcome::Refused("The private key file could not be read".to_string()));
    assert!(rig.logs.at("error").is_empty(), "a key-read failure is not logged as a connection failure");
}

#[tokio::test]
async fn a_refused_connection_is_reported_and_logged() {
    let failure = ConnectFailure::Failed("connect ECONNREFUSED 10.0.0.1:22".into());
    let rig = rig_with(NasConnector::failing(media_nas(), failure));
    let outcome = rig.engine.run(&rig.config(&[PHOTOS])).await;
    assert_eq!(outcome, BackupOutcome::Refused("SSH connection failed: connect ECONNREFUSED 10.0.0.1:22".to_string()));
    assert!(rig.logs.any_containing("error", &["SSH connection failed", "ECONNREFUSED"]), "{:?}", rig.logs.all());
    assert!(rig.progress.all().is_empty());
    assert!(!rig.dest.exists());
}

#[tokio::test]
async fn an_authentication_failure_is_reported_as_a_connection_failure() {
    let failure = ConnectFailure::Failed("All configured authentication methods failed".into());
    let rig = rig_with(NasConnector::failing(media_nas(), failure));
    let outcome = rig.engine.run(&rig.config(&[PHOTOS])).await;
    assert_eq!(outcome, BackupOutcome::Refused("SSH connection failed: All configured authentication methods failed".to_string()));
}

#[tokio::test]
async fn a_refused_run_answers_with_the_handler_payload() {
    let rig = rig_with(NasConnector::failing(media_nas(), ConnectFailure::NotConfigured));
    let outcome = rig.engine.run(&rig.config(&[PHOTOS])).await;
    assert_eq!(outcome.payload(), json!({ "ok": false, "error": "No active SFTP connection configured." }));
}

#[tokio::test]
async fn sources_that_are_not_a_list_are_refused_instead_of_crashing() {
    let rig = rig(media_nas());
    let config = json!({ "localDest": rig.dest.to_string_lossy(), "connectionId": "c1" });
    assert_eq!(rig.engine.run(&config).await, BackupOutcome::Refused("invalid sources".to_string()));
}

// ---- logging ----

#[tokio::test]
async fn a_run_logs_its_start_and_its_counts() {
    let rig = rig(media_nas());
    rig.run(&[PHOTOS]).await;
    assert!(rig.logs.any_containing("info", &["Backup started"]), "{:?}", rig.logs.all());
    assert!(rig.logs.any_containing("info", &["Backup complete", "3 downloaded", "0 skipped", "0 error"]), "{:?}", rig.logs.all());
}

#[tokio::test]
async fn a_source_that_cannot_be_walked_is_logged_as_an_error_with_its_reason() {
    let rig = rig(media_nas());
    rig.run(&["/mnt/user/media/Gone"]).await;
    assert!(rig.logs.any_containing("error", &["/mnt/user/media/Gone", "No such file"]), "{:?}", rig.logs.all());
}
