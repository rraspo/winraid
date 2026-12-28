//! The SMB backend: the Rust twin of `electron/backends/smb.test.js` and
//! `smb.duplicates.test.js`. The share is a temporary folder (`ShareRoot::
//! Directory`) standing in for `\\host\share`, so the copy, the size checks
//! and the timestamps run on a real file system.
//!
//! Not ported: the `SMB utimes failed` log line (the JS test mocks the file
//! system to make `utimes` fail; there is no portable way to make a real
//! `set_modified` fail on a file the process just wrote). Windows UNC path
//! building is pinned by the pure `destination_path` tests instead.

mod transfer_common;

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::json;
use tempfile::TempDir;
use transfer_common::scripted::job_fixture;
use winraid_lib::transfer::backend::{AbortSignal, Backend, TransferOptions, TransferOutcome};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::queue_data::{Job, JobStatus};
use winraid_lib::transfer::smb::{destination_path, unc_share, ShareAuth, ShareRoot, SmbBackend, SmbTarget};

#[derive(Default)]
struct RecordingAuth {
    calls: Mutex<Vec<(String, String, String)>>,
}

impl ShareAuth for RecordingAuth {
    fn net_use(&self, unc_share: &str, username: &str, password: &str) -> Result<(), TransferError> {
        self.calls.lock().unwrap().push((unc_share.to_string(), username.to_string(), password.to_string()));
        Ok(())
    }
}

struct Rig {
    source_dir: TempDir,
    share_dir: TempDir,
    auth: Arc<RecordingAuth>,
    started: Arc<Mutex<Vec<String>>>,
}

fn target(username: &str) -> SmbTarget {
    SmbTarget { host: "nas".into(), share: "media".into(), username: username.into(), password: if username.is_empty() { String::new() } else { "secret".into() }, remote_path: "/photos".into() }
}

impl Rig {
    fn new() -> Rig {
        Rig { source_dir: TempDir::new().unwrap(), share_dir: TempDir::new().unwrap(), auth: Arc::default(), started: Arc::default() }
    }

    fn backend(&self, username: &str) -> SmbBackend {
        SmbBackend::new(target(username), self.auth.clone(), ShareRoot::Directory(self.share_dir.path().to_path_buf()), Arc::new(|_level, _message| {}))
    }

    fn job(&self, relative: &str, bytes: usize) -> Job {
        let name = relative.rsplit('/').next().unwrap().to_string();
        let source = self.source_dir.path().join(&name);
        fs::write(&source, vec![b'x'; bytes]).unwrap();
        let mut job = job_fixture("job-1", &source.to_string_lossy(), relative, "conn-1");
        job.filename = name;
        job.status = JobStatus::Transferring;
        job
    }

    fn options(&self, protect: bool, rename: bool) -> TransferOptions {
        let started = self.started.clone();
        TransferOptions {
            signal: AbortSignal::new(),
            protect_preexisting: protect,
            rename_duplicates: rename,
            on_upload_start: Arc::new(move |target| started.lock().unwrap().push(target.to_string())),
        }
    }

    fn remote(&self, relative: &str) -> PathBuf {
        self.share_dir.path().join("photos").join(relative)
    }

    fn seed(&self, relative: &str, bytes: usize) {
        let path = self.remote(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'y'; bytes]).unwrap();
    }

    fn size_of(&self, relative: &str) -> Option<u64> {
        fs::metadata(self.remote(relative)).ok().map(|metadata| metadata.len())
    }

    async fn run(&self, job: &Job, protect: bool, rename: bool) -> Result<TransferOutcome, TransferError> {
        self.backend("").transfer(job, &|_, _| {}, self.options(protect, rename)).await
    }
}

// ---------------------------------------------------------------------------
// paths
// ---------------------------------------------------------------------------

#[test]
fn builds_the_unc_share_from_host_and_share() {
    assert_eq!(unc_share("nas.local", "media"), "\\\\nas.local\\media");
}

#[test]
fn joins_the_share_the_remote_base_and_the_rel_path_with_backslashes() {
    assert_eq!(destination_path("\\\\nas.local\\media", "/inbox", "show/a.mkv"), "\\\\nas.local\\media\\inbox\\show\\a.mkv");
    assert_eq!(destination_path("\\\\nas.local\\media", "\\photos\\", "a.jpg"), "\\\\nas.local\\media\\photos\\a.jpg");
}

#[test]
fn reads_the_smb_block_of_a_connection_record() {
    let record = json!({ "type": "smb", "smb": { "host": "nas.local", "share": "media", "username": "user", "password": "secret", "remotePath": "/photos" } });
    let target = SmbTarget::from_connection(&record).unwrap();
    assert_eq!(
        target,
        SmbTarget { host: "nas.local".into(), share: "media".into(), username: "user".into(), password: "secret".into(), remote_path: "/photos".into() }
    );
}

#[test]
fn reads_no_smb_target_without_a_host_or_a_share() {
    assert!(SmbTarget::from_connection(&json!({ "type": "smb", "smb": { "host": "nas.local" } })).is_none());
    assert!(SmbTarget::from_connection(&json!({ "type": "smb", "smb": { "share": "media" } })).is_none());
    assert!(SmbTarget::from_connection(&json!({ "type": "sftp", "sftp": { "host": "nas.local" } })).is_none());
}

// ---------------------------------------------------------------------------
// timestamps
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sets_the_destination_access_and_modification_times_from_the_source_after_the_copy() {
    let rig = Rig::new();
    let job = rig.job("photo.jpg", 1234);
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_748_766_600);
    File::options().write(true).open(&job.src_path).unwrap().set_times(fs::FileTimes::new().set_modified(mtime).set_accessed(mtime)).unwrap();

    rig.run(&job, false, false).await.unwrap();

    let copied = fs::metadata(rig.remote("photo.jpg")).unwrap();
    assert_eq!(copied.len(), 1234);
    let seconds = |time: SystemTime| time.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(seconds(copied.modified().unwrap()), 1_748_766_600);
}

// ---------------------------------------------------------------------------
// authentication, a missing source, interruption, progress
// ---------------------------------------------------------------------------

#[tokio::test]
async fn authenticates_the_share_once_per_job_when_the_connection_has_a_username() {
    let rig = Rig::new();
    rig.backend("user").transfer(&rig.job("a.jpg", 10), &|_, _| {}, rig.options(false, false)).await.unwrap();

    assert_eq!(*rig.auth.calls.lock().unwrap(), vec![("\\\\nas\\media".to_string(), "user".to_string(), "secret".to_string())]);
}

#[tokio::test]
async fn does_not_authenticate_without_a_username() {
    let rig = Rig::new();
    rig.run(&rig.job("a.jpg", 10), false, false).await.unwrap();

    assert!(rig.auth.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fails_with_enoent_when_the_source_file_is_missing() {
    let rig = Rig::new();
    let job = rig.job("a.jpg", 10);
    fs::remove_file(&job.src_path).unwrap();

    let error = rig.run(&job, false, false).await.unwrap_err();

    assert_eq!(error.code.as_deref(), Some("ENOENT"));
    assert!(!rig.remote("a.jpg").exists());
}

#[tokio::test]
async fn creates_the_destination_folder_chain() {
    let rig = Rig::new();
    rig.run(&rig.job("deep/er/a.jpg", 10), false, false).await.unwrap();

    assert_eq!(rig.size_of("deep/er/a.jpg"), Some(10));
}

#[tokio::test]
async fn reports_progress_up_to_the_whole_file() {
    let rig = Rig::new();
    let job = rig.job("a.jpg", 300_000);
    let seen: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    let record = seen.clone();

    rig.backend("").transfer(&job, &move |done, total| record.lock().unwrap().push((done, total)), rig.options(false, false)).await.unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.last(), Some(&(300_000, 300_000)));
    assert!(seen.windows(2).all(|pair| pair[0].0 <= pair[1].0), "progress never goes back");
}

// A defect of the JS backend (it ignores the abort signal) the port fixes: a
// cancel or an interrupt must stop an SMB copy as it does an SFTP one.
#[tokio::test]
async fn stops_the_copy_and_fails_with_abort_err_when_the_signal_is_aborted() {
    let rig = Rig::new();
    let job = rig.job("big.bin", 5_000_000);
    let options = rig.options(false, false);
    options.signal.abort();

    let error = rig.backend("").transfer(&job, &|_, _| {}, options).await.unwrap_err();

    assert_eq!(error.code.as_deref(), Some("ABORT_ERR"));
    assert_ne!(rig.size_of("big.bin"), Some(5_000_000), "an aborted copy is not left looking complete");
}

// ---------------------------------------------------------------------------
// skip integrity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn copies_instead_of_skipping_when_the_destination_exists_with_a_different_size() {
    let rig = Rig::new();
    rig.seed("a.jpg", 5);

    let outcome = rig.run(&rig.job("a.jpg", 100), false, false).await.unwrap();

    assert!(!outcome.skipped);
    assert_eq!(rig.size_of("a.jpg"), Some(100));
}

#[tokio::test]
async fn skips_only_when_the_destination_size_matches_the_source_size() {
    let rig = Rig::new();
    rig.seed("a.jpg", 100);
    let before = fs::metadata(rig.remote("a.jpg")).unwrap().modified().unwrap();

    let outcome = rig.run(&rig.job("a.jpg", 100), false, false).await.unwrap();

    assert!(outcome.skipped);
    assert_eq!(fs::metadata(rig.remote("a.jpg")).unwrap().modified().unwrap(), before, "a skip leaves the file alone");
}

// ---------------------------------------------------------------------------
// duplicate handling for delete-local connections
// ---------------------------------------------------------------------------

#[tokio::test]
async fn renames_to_name_1_ext_when_the_target_exists_and_rename_duplicates_is_on() {
    let rig = Rig::new();
    rig.seed("movie.mkv", 5);

    let outcome = rig.run(&rig.job("movie.mkv", 100), true, true).await.unwrap();

    assert_eq!(outcome.renamed_to.as_deref(), Some("movie (1).mkv"));
    assert_eq!(rig.size_of("movie (1).mkv"), Some(100));
    assert_eq!(rig.size_of("movie.mkv"), Some(5));
    assert_eq!(*rig.started.lock().unwrap(), vec!["movie (1).mkv"]);
}

#[tokio::test]
async fn probes_past_taken_counters_to_the_first_free_name() {
    let rig = Rig::new();
    rig.seed("movie.mkv", 5);
    rig.seed("movie (1).mkv", 5);
    rig.seed("movie (2).mkv", 5);

    let outcome = rig.run(&rig.job("movie.mkv", 100), true, true).await.unwrap();

    assert_eq!(outcome.renamed_to.as_deref(), Some("movie (3).mkv"));
}

#[tokio::test]
async fn reports_a_conflict_without_copying_when_rename_duplicates_is_off_even_at_the_same_size() {
    let rig = Rig::new();
    rig.seed("movie.mkv", 100);

    let outcome = rig.run(&rig.job("movie.mkv", 100), true, false).await.unwrap();

    assert!(outcome.conflict);
    assert!(!outcome.skipped);
    assert_eq!(rig.size_of("movie.mkv"), Some(100));
    assert!(rig.started.lock().unwrap().is_empty());
    assert_eq!(fs::read(rig.remote("movie.mkv")).unwrap()[0], b'y', "the file already there was not written over");
}

#[tokio::test]
async fn copies_normally_at_the_original_name_when_the_target_is_free() {
    let rig = Rig::new();

    let outcome = rig.run(&rig.job("movie.mkv", 100), true, true).await.unwrap();

    assert_eq!(outcome, TransferOutcome::default());
    assert_eq!(rig.size_of("movie.mkv"), Some(100));
    assert_eq!(*rig.started.lock().unwrap(), vec!["movie.mkv"]);
}

#[tokio::test]
async fn skips_when_a_retried_job_finds_its_own_completed_copy_same_size_at_target_rel_path() {
    let rig = Rig::new();
    rig.seed("movie.mkv", 5);
    rig.seed("movie (1).mkv", 100);
    let mut job = rig.job("movie.mkv", 100);
    job.target_rel_path = Some("movie (1).mkv".into());

    let outcome = rig.run(&job, true, true).await.unwrap();

    assert!(outcome.skipped);
}

#[tokio::test]
async fn overwrites_its_own_partial_copy_on_retry_different_size_at_target_rel_path() {
    let rig = Rig::new();
    rig.seed("movie.mkv", 5);
    rig.seed("movie (1).mkv", 30);
    let mut job = rig.job("movie.mkv", 100);
    job.target_rel_path = Some("movie (1).mkv".into());

    let outcome = rig.run(&job, true, true).await.unwrap();

    assert_eq!(outcome, TransferOutcome { renamed_to: Some("movie (1).mkv".into()), ..TransferOutcome::default() });
    assert_eq!(rig.size_of("movie (1).mkv"), Some(100));
    assert_eq!(rig.size_of("movie.mkv"), Some(5));
}

#[tokio::test]
async fn keeps_legacy_skip_semantics_when_protect_preexisting_is_off_copy_connections() {
    let rig = Rig::new();
    rig.seed("same.mkv", 100);

    let outcome = rig.run(&rig.job("same.mkv", 100), false, true).await.unwrap();

    assert!(outcome.skipped);
}

#[allow(dead_code)]
fn unused(_: &Path) {}
