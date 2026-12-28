//! The SFTP backend over the fake NAS and the real connection pool: the Rust
//! twin of `electron/backends/sftp.test.js`, `sftp.duplicates.test.js` and
//! `sftp.verify.test.js` (same scenarios, same names in snake_case).
//!
//! The source files are real files in a temporary folder; the NAS is
//! `transfer_common::nas::FakeNas`, which keeps what is uploaded and counts
//! what the backend did.

mod transfer_common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tempfile::TempDir;
use transfer_common::nas::*;
use transfer_common::*;
use winraid_lib::remote::ssh::SshTarget;
use winraid_lib::transfer::backend::{AbortSignal, Backend, TransferOptions, TransferOutcome};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::pool::{ConnectionPool, IDLE_CLOSE_MS};
use winraid_lib::transfer::queue_data::{Job, JobStatus};
use winraid_lib::transfer::sftp::{build_remote_path, SftpBackend, SftpTarget};

const BASE: &str = "/base";

struct Rig {
    dir: TempDir,
    nas: Arc<FakeNas>,
    pool: Arc<ConnectionPool<FakeOpener>>,
    uploads_started: Arc<Mutex<Vec<String>>>,
}

fn login(password: &str) -> SshTarget {
    SshTarget { host: "nas.local".into(), port: 22, username: "user".into(), password: Some(password.into()), key_path: None }
}

impl Rig {
    fn new() -> Rig {
        let clock = ManualClock::new();
        let nas = FakeNas::new(clock.clone());
        let pool = ConnectionPool::new(FakeOpener { nas: nas.clone() }, clock, IDLE_CLOSE_MS);
        let rig = Rig { dir: TempDir::new().unwrap(), nas, pool, uploads_started: Arc::default() };
        rig.nas.seed_dir("/");
        rig.nas.seed_dir(BASE);
        rig
    }

    fn backend(&self, key: &str, password: &str, remote_path: &str) -> SftpBackend<FakeOpener> {
        SftpBackend::new(
            self.pool.clone(),
            key.to_string(),
            SftpTarget { login: login(password), remote_path: remote_path.to_string() },
            Arc::new(|_level, _message| {}),
        )
    }

    fn default_backend(&self) -> SftpBackend<FakeOpener> {
        self.backend("conn-1", "secret", BASE)
    }

    /// A job over a real source file of `bytes` bytes.
    fn job(&self, relative: &str, bytes: usize) -> Job {
        let name = relative.rsplit(['/', '\\']).next().unwrap().to_string();
        let source = self.dir.path().join(format!("{}-{name}", self.uploads_started.lock().unwrap().len()));
        std::fs::write(&source, vec![b'x'; bytes]).unwrap();
        let mut job = transfer_common::scripted::job_fixture("job-1", &source.to_string_lossy(), relative, "conn-1");
        job.filename = name;
        job.status = JobStatus::Transferring;
        job
    }

    fn options(&self, protect: bool, rename: bool) -> TransferOptions {
        let started = self.uploads_started.clone();
        TransferOptions {
            signal: AbortSignal::new(),
            protect_preexisting: protect,
            rename_duplicates: rename,
            on_upload_start: Arc::new(move |target| started.lock().unwrap().push(target.to_string())),
        }
    }

    async fn run(&self, backend: &SftpBackend<FakeOpener>, job: &Job) -> Result<TransferOutcome, TransferError> {
        backend.transfer(job, &|_, _| {}, self.options(false, false)).await
    }

    fn announced(&self) -> Vec<String> {
        self.uploads_started.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------
// remote path construction
// ---------------------------------------------------------------------------

#[test]
fn builds_the_remote_path_normalizing_backslashes() {
    assert_eq!(build_remote_path("/base", "sub\\dir\\f.mkv"), "/base/sub/dir/f.mkv");
}

#[test]
fn builds_the_remote_path_collapsing_duplicate_slashes_from_a_trailing_base_and_a_leading_rel_path() {
    assert_eq!(build_remote_path("/base//nested/", "//extra//f.mkv"), "/base/nested/extra/f.mkv");
}

#[tokio::test]
async fn normalizes_backslashes_to_forward_slashes_when_joining_base_and_rel_path() {
    let rig = Rig::new();
    let job = rig.job("sub\\dir\\f.mkv", 10);

    rig.run(&rig.default_backend(), &job).await.unwrap();

    assert_eq!(rig.nas.stat_paths()[0], "/base/sub/dir/f.mkv");
}

#[tokio::test]
async fn collapses_duplicate_slashes_from_a_trailing_base_and_a_leading_rel_path() {
    let rig = Rig::new();
    let job = rig.job("//extra//f.mkv", 10);

    rig.run(&rig.backend("conn-1", "secret", "/base//nested/"), &job).await.unwrap();

    assert_eq!(rig.nas.stat_paths()[0], "/base/nested/extra/f.mkv");
}

#[tokio::test]
async fn lands_a_job_under_its_remote_dest_instead_of_the_connection_root() {
    let rig = Rig::new();
    let mut job = rig.job("f.mkv", 10);
    job.remote_dest = Some("/other/dropped".into());

    rig.run(&rig.default_backend(), &job).await.unwrap();

    assert!(rig.nas.has("/other/dropped/f.mkv"));
}

// ---------------------------------------------------------------------------
// creating the folder chain
// ---------------------------------------------------------------------------

async fn mkdir_that_reports(status: u32, message: &str) -> (Rig, Result<TransferOutcome, TransferError>) {
    let rig = Rig::new();
    let failure = TransferError::sftp(status, message);
    rig.nas.script_mkdir_error(Some(failure));
    let job = rig.job("sub/f.mkv", 10);
    let outcome = rig.run(&rig.default_backend(), &job).await;
    (rig, outcome)
}

#[tokio::test]
async fn resolves_without_failing_when_mkdir_reports_code_4_the_folder_already_exists() {
    let (rig, outcome) = mkdir_that_reports(4, "Failure").await;
    assert_eq!(outcome.unwrap(), TransferOutcome::default());
    assert_eq!(rig.nas.put_calls().len(), 1);
}

#[tokio::test]
async fn resolves_without_failing_when_mkdir_reports_code_11_the_folder_already_exists() {
    let (rig, outcome) = mkdir_that_reports(11, "Failure").await;
    assert_eq!(outcome.unwrap(), TransferOutcome::default());
    assert_eq!(rig.nas.put_calls().len(), 1);
}

#[tokio::test]
async fn rejects_when_mkdir_fails_with_a_genuine_error_code() {
    let (rig, outcome) = mkdir_that_reports(2, "Permission denied").await;
    assert_eq!(outcome.unwrap_err().status, Some(2));
    assert!(rig.nas.put_calls().is_empty());
}

// ---------------------------------------------------------------------------
// progress and interruption
// ---------------------------------------------------------------------------

#[tokio::test]
async fn forwards_the_upload_progress_to_on_progress_as_bytes_done_and_total() {
    let rig = Rig::new();
    rig.nas.script_next(|ctx| async move {
        ctx.step(250);
        ctx.step(1000);
        ctx.complete();
        Ok(())
    });
    let job = rig.job("p.mkv", 1000);
    let seen: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    let record = seen.clone();

    rig.default_backend().transfer(&job, &move |done, total| record.lock().unwrap().push((done, total)), rig.options(false, false)).await.unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.first(), Some(&(250, 1000)));
    assert!(seen.iter().all(|(_, total)| *total == 1000));
    assert_eq!(seen.last(), Some(&(1000, 1000)));
}

#[tokio::test]
async fn closes_the_jobs_sftp_channel_and_rejects_with_abort_err_when_the_signal_aborts_mid_upload() {
    let rig = Rig::new();
    let _hold = rig.nas.hold_next();
    let job = rig.job("a.mkv", 1000);
    let options = rig.options(false, false);
    let signal = options.signal.clone();
    let backend = Arc::new(rig.default_backend());
    let running = {
        let backend = backend.clone();
        let job = job.clone();
        tokio::spawn(async move { backend.transfer(&job, &|_, _| {}, options).await })
    };
    real_sleep(80).await;

    signal.abort();
    let error = running.await.unwrap().unwrap_err();

    assert_eq!(error.code.as_deref(), Some("ABORT_ERR"));
    assert_eq!(rig.nas.channels_opened(), 1);
    assert_eq!(rig.nas.open_links(), 1, "the connection stays; only the channel is closed");
}

// ---------------------------------------------------------------------------
// the pooled connection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn runs_consecutive_jobs_of_a_connection_over_one_ssh_connection_and_leaves_it_open() {
    let rig = Rig::new();
    let backend = rig.default_backend();
    for name in ["a.mkv", "b.mkv", "c.mkv"] {
        rig.run(&backend, &rig.job(name, 10)).await.unwrap();
    }

    assert_eq!(rig.nas.connect_count(), 1);
    assert_eq!(rig.nas.connect_ends(), 0);
    assert_eq!(rig.nas.put_calls().len(), 3);
}

#[tokio::test]
async fn keeps_the_connection_after_an_sftp_status_error_the_server_answered_the_link_is_fine() {
    let rig = Rig::new();
    let backend = rig.default_backend();
    rig.nas.fail_next(TransferError::sftp(3, "Permission denied"), 0);

    let error = rig.run(&backend, &rig.job("a.mkv", 10)).await.unwrap_err();
    assert_eq!(error.status, Some(3));
    rig.run(&backend, &rig.job("b.mkv", 10)).await.unwrap();

    assert_eq!(rig.nas.connect_count(), 1);
}

#[tokio::test]
async fn discards_the_connection_after_a_transport_error_and_opens_a_new_one_for_the_next_job() {
    let rig = Rig::new();
    let backend = rig.default_backend();
    rig.nas.fail_next(os_error_with("EPIPE", "write EPIPE"), 0);

    let error = rig.run(&backend, &rig.job("a.mkv", 10)).await.unwrap_err();
    assert_eq!(error.code.as_deref(), Some("EPIPE"));
    assert_eq!(rig.nas.connect_ends(), 1);
    rig.run(&backend, &rig.job("b.mkv", 10)).await.unwrap();

    assert_eq!(rig.nas.connect_count(), 2);
}

#[tokio::test]
async fn runs_jobs_at_once_over_one_ssh_connection_each_on_its_own_sftp_channel() {
    let rig = Rig::new();
    let backend = Arc::new(rig.default_backend());
    let holds: Vec<Hold> = ["a.mkv", "b.mkv", "c.mkv"].iter().map(|name| rig.nas.hold_for(&format!("{BASE}/{name}"))).collect();
    let running: Vec<_> = ["a.mkv", "b.mkv", "c.mkv"]
        .iter()
        .map(|name| {
            let backend = backend.clone();
            let job = rig.job(name, 10);
            let options = rig.options(false, false);
            tokio::spawn(async move { backend.transfer(&job, &|_, _| {}, options).await })
        })
        .collect();
    real_sleep(100).await;
    for hold in &holds {
        hold.release();
    }
    for upload in running {
        upload.await.unwrap().unwrap();
    }

    assert_eq!(rig.nas.connect_count(), 1);
    assert_eq!(rig.nas.channels_opened(), 3);
}

#[tokio::test]
async fn probes_a_destination_folder_once_per_connection_not_once_per_file() {
    let rig = Rig::new();
    rig.nas.seed_dir("/base/batch");
    let backend = rig.default_backend();

    for name in ["a.mkv", "b.mkv", "c.mkv"] {
        rig.run(&backend, &rig.job(&format!("batch/{name}"), 10)).await.unwrap();
    }

    assert_eq!(rig.nas.stat_paths().iter().filter(|path| path.as_str() == "/base/batch").count(), 1);
    assert_eq!(rig.nas.put_calls().len(), 3);
}

#[tokio::test]
async fn recreates_a_folder_removed_on_the_nas_since_it_was_last_seen_and_uploads_once_more() {
    let rig = Rig::new();
    rig.nas.seed_dir("/base/batch");
    let backend = rig.default_backend();
    rig.run(&backend, &rig.job("batch/a.mkv", 10)).await.unwrap();

    rig.nas.remove("/base/batch");
    rig.run(&backend, &rig.job("batch/b.mkv", 10)).await.unwrap();

    assert!(rig.nas.has("/base/batch/b.mkv"));
    assert!(rig.nas.mkdir_calls().contains(&"/base/batch".to_string()), "{:?}", rig.nas.mkdir_calls());
    assert_eq!(rig.nas.put_calls().len(), 3, "the failed attempt, then the retry, after the first job's own");
}

#[tokio::test]
async fn reports_a_missing_folder_it_had_just_checked_without_retrying() {
    let rig = Rig::new();
    rig.nas.fail_next(TransferError::sftp(2, "No such file"), 0);

    let error = rig.run(&rig.default_backend(), &rig.job("batch/a.mkv", 10)).await.unwrap_err();

    assert_eq!(error.status, Some(2));
    assert_eq!(rig.nas.put_calls().len(), 1);
}

#[tokio::test]
async fn gives_the_job_after_an_aborted_one_a_fresh_channel_on_the_same_connection() {
    let rig = Rig::new();
    let backend = Arc::new(rig.default_backend());
    let _hold = rig.nas.hold_next();
    let options = rig.options(false, false);
    let signal = options.signal.clone();
    let first = rig.job("a.mkv", 10);
    let aborted = {
        let backend = backend.clone();
        tokio::spawn(async move { backend.transfer(&first, &|_, _| {}, options).await })
    };
    real_sleep(80).await;
    signal.abort();
    assert_eq!(aborted.await.unwrap().unwrap_err().code.as_deref(), Some("ABORT_ERR"));

    rig.run(&backend, &rig.job("b.mkv", 10)).await.unwrap();

    assert_eq!(rig.nas.connect_count(), 1);
    assert_eq!(rig.nas.channels_opened(), 2);
}

#[tokio::test]
async fn opens_a_new_connection_when_the_connection_settings_changed() {
    let rig = Rig::new();

    rig.run(&rig.backend("conn-1", "secret", BASE), &rig.job("a.mkv", 10)).await.unwrap();
    rig.run(&rig.backend("conn-1", "changed", BASE), &rig.job("b.mkv", 10)).await.unwrap();

    assert_eq!(rig.nas.connect_count(), 2);
    assert_eq!(rig.nas.connect_ends(), 1);
}

#[tokio::test]
async fn never_shares_a_connection_between_two_configured_connections() {
    let rig = Rig::new();

    rig.run(&rig.backend("conn-1", "secret", BASE), &rig.job("a.mkv", 10)).await.unwrap();
    rig.run(&rig.backend("conn-2", "secret", BASE), &rig.job("b.mkv", 10)).await.unwrap();

    assert_eq!(rig.nas.connect_count(), 2);
}

// ---------------------------------------------------------------------------
// the connection closing under a pending request
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_with_connection_lost_when_the_ssh_connection_closes_and_the_reply_never_comes() {
    let rig = Rig::new();
    let _never_replied = rig.nas.hold_next();
    let backend = Arc::new(rig.default_backend());
    let job = rig.job("a.mkv", 10);
    let options = rig.options(false, false);
    let running = {
        let backend = backend.clone();
        tokio::spawn(async move { backend.transfer(&job, &|_, _| {}, options).await })
    };
    real_sleep(80).await;

    rig.nas.drop_all();

    let error = tokio::time::timeout(std::time::Duration::from_secs(2), running).await.expect("does not hang").unwrap().unwrap_err();
    assert_eq!(error.message, "Connection lost");
}

#[tokio::test]
async fn rejects_with_connection_lost_carrying_the_cause_when_the_ssh_connection_errors_mid_request() {
    let rig = Rig::new();
    let _never_replied = rig.nas.hold_next();
    let backend = Arc::new(rig.default_backend());
    let job = rig.job("a.mkv", 10);
    let options = rig.options(false, false);
    let running = {
        let backend = backend.clone();
        tokio::spawn(async move { backend.transfer(&job, &|_, _| {}, options).await })
    };
    real_sleep(80).await;

    rig.nas.fail_open_links("read ECONNRESET");

    let error = tokio::time::timeout(std::time::Duration::from_secs(2), running).await.expect("does not hang").unwrap().unwrap_err();
    assert_eq!(error.message, "Connection lost: read ECONNRESET");
}

#[tokio::test]
async fn releases_the_job_when_its_sftp_channel_ends_on_its_own_and_the_next_job_gets_a_new_connection() {
    let rig = Rig::new();
    let _never_replied = rig.nas.hold_next();
    let backend = Arc::new(rig.default_backend());
    let job = rig.job("a.mkv", 10);
    let options = rig.options(false, false);
    let running = {
        let backend = backend.clone();
        tokio::spawn(async move { backend.transfer(&job, &|_, _| {}, options).await })
    };
    real_sleep(80).await;

    rig.nas.end_channels_by_server();

    let error = tokio::time::timeout(std::time::Duration::from_secs(2), running).await.expect("does not hang").unwrap().unwrap_err();
    assert_eq!(error.message, "Connection lost");
    rig.run(&backend, &rig.job("b.mkv", 10)).await.unwrap();
    assert!(rig.nas.has("/base/b.mkv"));
}

// ---------------------------------------------------------------------------
// duplicate handling for delete-local connections
// ---------------------------------------------------------------------------

async fn protected(rig: &Rig, job: &Job, rename: bool) -> TransferOutcome {
    rig.default_backend().transfer(job, &|_, _| {}, rig.options(true, rename)).await.unwrap()
}

#[tokio::test]
async fn renames_to_name_1_ext_when_the_target_exists_and_rename_duplicates_is_on() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 5);
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, true).await;

    assert_eq!(outcome.renamed_to.as_deref(), Some("movie (1).mkv"));
    assert_eq!(rig.nas.put_remotes(), vec!["/base/movie (1).mkv"]);
    assert_eq!(rig.nas.file("/base/movie.mkv").unwrap().size, 5, "the file already there is untouched");
    assert_eq!(rig.announced(), vec!["movie (1).mkv"]);
}

#[tokio::test]
async fn probes_past_taken_counters_to_the_first_free_name() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 5);
    rig.nas.seed_file("/base/movie (1).mkv", 5);
    rig.nas.seed_file("/base/movie (2).mkv", 5);
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, true).await;

    assert_eq!(outcome.renamed_to.as_deref(), Some("movie (3).mkv"));
}

#[tokio::test]
async fn renames_even_when_the_remote_file_has_the_same_size_a_fresh_job_never_wrote_it() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 100);
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, true).await;

    assert_eq!(outcome.renamed_to.as_deref(), Some("movie (1).mkv"));
    assert!(!outcome.skipped);
}

#[tokio::test]
async fn reports_a_conflict_without_uploading_when_rename_duplicates_is_off() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 5);
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, false).await;

    assert_eq!(outcome, TransferOutcome { conflict: true, ..TransferOutcome::default() });
    assert!(rig.nas.put_calls().is_empty());
    assert!(rig.announced().is_empty());
}

#[tokio::test]
async fn reports_a_conflict_even_for_a_same_size_remote_file_never_silently_skips_a_fresh_job() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 100);
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, false).await;

    assert!(outcome.conflict);
    assert!(!outcome.skipped);
}

#[tokio::test]
async fn uploads_normally_at_the_original_name_when_the_target_is_free() {
    let rig = Rig::new();
    let job = rig.job("movie.mkv", 100);

    let outcome = protected(&rig, &job, true).await;

    assert_eq!(outcome, TransferOutcome::default());
    assert_eq!(rig.nas.put_remotes(), vec!["/base/movie.mkv"]);
    assert_eq!(rig.announced(), vec!["movie.mkv"]);
}

#[tokio::test]
async fn skips_when_a_retried_job_finds_its_own_completed_upload_same_size_at_target_rel_path() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 5);
    rig.nas.seed_file("/base/movie (1).mkv", 100);
    let mut job = rig.job("movie.mkv", 100);
    job.target_rel_path = Some("movie (1).mkv".into());

    let outcome = protected(&rig, &job, true).await;

    assert!(outcome.skipped);
    assert!(rig.nas.put_calls().is_empty());
}

#[tokio::test]
async fn overwrites_its_own_partial_upload_on_retry_different_size_at_target_rel_path() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/movie.mkv", 5);
    rig.nas.seed_file("/base/movie (1).mkv", 30);
    let mut job = rig.job("movie.mkv", 100);
    job.target_rel_path = Some("movie (1).mkv".into());

    let outcome = protected(&rig, &job, true).await;

    assert_eq!(outcome, TransferOutcome { renamed_to: Some("movie (1).mkv".into()), ..TransferOutcome::default() });
    assert_eq!(rig.nas.put_remotes(), vec!["/base/movie (1).mkv"]);
    assert_eq!(rig.nas.file("/base/movie (1).mkv").unwrap().size, 100);
}

#[tokio::test]
async fn keeps_legacy_skip_overwrite_semantics_when_protect_preexisting_is_off_copy_connections() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/same.mkv", 100);
    rig.nas.seed_file("/base/different.mkv", 5);
    let backend = rig.default_backend();

    let skipped = backend.transfer(&rig.job("same.mkv", 100), &|_, _| {}, rig.options(false, true)).await.unwrap();
    let overwritten = backend.transfer(&rig.job("different.mkv", 100), &|_, _| {}, rig.options(false, true)).await.unwrap();

    assert!(skipped.skipped);
    assert_eq!(overwritten, TransferOutcome::default());
    assert_eq!(rig.nas.put_remotes(), vec!["/base/different.mkv"]);
}

// ---------------------------------------------------------------------------
// skip integrity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn uploads_instead_of_skipping_when_the_remote_file_exists_with_a_different_size() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/f.mkv", 5);

    let outcome = rig.run(&rig.default_backend(), &rig.job("f.mkv", 100)).await.unwrap();

    assert!(!outcome.skipped);
    assert_eq!(rig.nas.put_calls().len(), 1);
}

#[tokio::test]
async fn skips_only_when_the_remote_size_matches_the_local_size() {
    let rig = Rig::new();
    rig.nas.seed_file("/base/f.mkv", 100);

    let outcome = rig.run(&rig.default_backend(), &rig.job("f.mkv", 100)).await.unwrap();

    assert!(outcome.skipped);
    assert!(rig.nas.put_calls().is_empty());
}

#[tokio::test]
async fn still_uploads_normally_when_the_remote_file_does_not_exist() {
    let rig = Rig::new();

    let outcome = rig.run(&rig.default_backend(), &rig.job("f.mkv", 100)).await.unwrap();

    assert_eq!(outcome, TransferOutcome::default());
    assert_eq!(rig.nas.file("/base/f.mkv").unwrap().size, 100);
}

// ---------------------------------------------------------------------------
// reading the connection record
// ---------------------------------------------------------------------------

#[test]
fn reads_the_sftp_block_of_a_connection_record() {
    let record = json!({ "type": "sftp", "sftp": { "host": "nas.local", "port": 22, "username": "user", "password": "secret", "remotePath": "/mnt/user/media" } });
    let target = SftpTarget::from_connection(&record).unwrap();
    assert_eq!((target.login.host.as_str(), target.login.port, target.remote_path.as_str()), ("nas.local", 22, "/mnt/user/media"));
}

#[test]
fn reads_no_sftp_target_from_another_type_or_a_record_without_a_host() {
    assert!(SftpTarget::from_connection(&json!({ "type": "smb", "smb": { "host": "nas.local" } })).is_none());
    assert!(SftpTarget::from_connection(&json!({ "type": "sftp", "sftp": { "host": "" } })).is_none());
}

#[allow(dead_code)]
fn unused(_: &Path) {}
