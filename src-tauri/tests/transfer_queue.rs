//! The persisted job queue: the Rust twin of `electron/queue.test.js` and
//! `electron/queue-data.test.js` (same scenarios, same names in snake_case),
//! plus the file-compatibility pins: the Rust queue reads the `queue.json`
//! Electron wrote and writes one Electron reads, because the two builds share
//! one user-data folder during the port.
//!
//! The debounce runs on the manual clock: the host calls `persist_due()`
//! every few tens of milliseconds and a change is written once it is 200 ms
//! old. `flush()` is the quit handler.

mod transfer_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;
use transfer_common::*;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::transfer::queue::{queue_file, EnqueueOptions, JobQueue, JobUpdate, QueueDeps, QueueStore, PERSIST_DEBOUNCE_MS};
use winraid_lib::transfer::queue_data::{normalize_queue_data, queue_file_value, ClearedEntry, Job, JobStatus, QueueData, MAX_CLEARED_ENTRIES};

const FIXTURE: &str = include_str!("fixtures/queue-3.2.0.json");

struct Rig {
    dir: TempDir,
    clock: Arc<ManualClock>,
    logs: Arc<Mutex<Vec<(LogLevel, String)>>>,
    ids: Arc<Mutex<u32>>,
}

impl Rig {
    fn new() -> Rig {
        Rig { dir: TempDir::new().unwrap(), clock: ManualClock::new(), logs: Arc::default(), ids: Arc::default() }
    }

    fn file(&self) -> PathBuf {
        queue_file(self.dir.path())
    }

    /// Opens (or re-opens: a restart) the queue over the folder.
    fn open(&self) -> Arc<JobQueue> {
        let logs = self.logs.clone();
        let ids = self.ids.clone();
        JobQueue::open(
            self.file(),
            QueueDeps {
                clock: self.clock.clone(),
                new_id: Arc::new(move || {
                    let mut counter = ids.lock().unwrap();
                    *counter += 1;
                    format!("id-{counter}")
                }),
                log: Arc::new(move |level, message| logs.lock().unwrap().push((level, message.to_string()))),
            },
        )
    }

    fn write_raw(&self, text: &str) {
        fs::write(self.file(), text).unwrap();
    }

    fn on_disk(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.file()).unwrap()).unwrap()
    }

    fn file_exists(&self) -> bool {
        self.file().exists()
    }

    /// Time passes and the host's persist tick runs.
    fn pass(&self, queue: &JobQueue, milliseconds: i64) {
        self.clock.advance(milliseconds);
        queue.persist_due();
    }

    fn warnings(&self) -> Vec<String> {
        self.logs.lock().unwrap().iter().filter(|(level, _)| *level == LogLevel::Warn).map(|(_, text)| text.clone()).collect()
    }
}

fn copy(connection: &str) -> EnqueueOptions {
    EnqueueOptions { connection_id: Some(connection.to_string()), ..EnqueueOptions::default() }
}

fn status_update(status: JobStatus) -> JobUpdate {
    JobUpdate { status: Some(status), ..JobUpdate::default() }
}

fn find(queue: &JobQueue, id: &str) -> Job {
    queue.list_jobs().into_iter().find(|job| job.id == id).unwrap_or_else(|| panic!("no job {id}"))
}

fn ids_of(queue: &JobQueue) -> Vec<String> {
    let mut ids: Vec<String> = queue.list_jobs().into_iter().map(|job| job.id).collect();
    ids.sort();
    ids
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

// ---------------------------------------------------------------------------
// queue.test.js
// ---------------------------------------------------------------------------

#[test]
fn enqueue_derives_filename_from_either_slash_style_and_applies_documented_defaults() {
    let rig = Rig::new();
    let queue = rig.open();

    let windows_id = queue.enqueue("C:\\media\\a.mkv", EnqueueOptions::default());
    let windows_job = find(&queue, &windows_id);
    assert_eq!(windows_job.id, windows_id);
    assert_eq!(windows_job.filename, "a.mkv");
    assert_eq!(windows_job.rel_path, "a.mkv");
    assert_eq!(windows_job.operation, "copy");
    assert_eq!(windows_job.status, JobStatus::Pending);
    assert_eq!(windows_job.progress, 0.0);
    assert_eq!(windows_job.retries, 0);
    assert_eq!(windows_job.created_at, rig.clock.now());

    let posix_id = queue.enqueue(
        "/media/b.mkv",
        EnqueueOptions {
            rel_path: Some("shows/b.mkv".into()),
            operation: Some("move".into()),
            size: Some(42),
            connection_id: Some("conn-1".into()),
            ..EnqueueOptions::default()
        },
    );
    let posix_job = find(&queue, &posix_id);
    assert_eq!(posix_job.filename, "b.mkv");
    assert_eq!(posix_job.rel_path, "shows/b.mkv");
    assert_eq!(posix_job.operation, "move");
    assert_eq!(posix_job.size, Some(42));
    assert_eq!(posix_job.connection_id.as_deref(), Some("conn-1"));
}

#[test]
fn list_jobs_returns_jobs_newest_first() {
    let rig = Rig::new();
    let queue = rig.open();

    let first = queue.enqueue("/media/first.mkv", EnqueueOptions::default());
    rig.clock.advance(1_000);
    let second = queue.enqueue("/media/second.mkv", EnqueueOptions::default());
    rig.clock.advance(1_000);
    let third = queue.enqueue("/media/third.mkv", EnqueueOptions::default());

    let ordered: Vec<String> = queue.list_jobs().into_iter().map(|job| job.id).collect();
    assert_eq!(ordered, vec![third, second, first]);
}

#[test]
fn list_jobs_keeps_queue_order_for_jobs_created_in_the_same_millisecond() {
    let rig = Rig::new();
    let queue = rig.open();

    let first = queue.enqueue("/media/first.mkv", EnqueueOptions::default());
    let second = queue.enqueue("/media/second.mkv", EnqueueOptions::default());

    let ordered: Vec<String> = queue.list_jobs().into_iter().map(|job| job.id).collect();
    assert_eq!(ordered, vec![first, second]);
}

#[test]
fn get_next_pending_returns_the_oldest_pending_job_or_none_when_none_are_pending() {
    let rig = Rig::new();
    let queue = rig.open();

    let oldest = queue.enqueue("/media/oldest.mkv", EnqueueOptions::default());
    rig.clock.advance(1_000);
    queue.enqueue("/media/newer.mkv", EnqueueOptions::default());

    assert_eq!(queue.get_next_pending(&|_| true).unwrap().id, oldest);

    for job in queue.list_jobs() {
        queue.update_job(&job.id, status_update(JobStatus::Done));
    }
    assert!(queue.get_next_pending(&|_| true).is_none());
}

#[test]
fn get_next_pending_returns_the_oldest_pending_job_the_filter_accepts_skipping_the_ones_it_refuses() {
    let rig = Rig::new();
    let queue = rig.open();

    let blocked = queue.enqueue("/media/blocked.mkv", EnqueueOptions::default());
    rig.clock.advance(1_000);
    let next = queue.enqueue("/media/next.mkv", EnqueueOptions::default());
    rig.clock.advance(1_000);
    queue.enqueue("/media/newest.mkv", EnqueueOptions::default());

    assert_eq!(queue.get_next_pending(&|job| job.id != blocked).unwrap().id, next);
    assert!(queue.get_next_pending(&|_| false).is_none());
}

#[test]
fn on_pending_tells_listeners_when_a_job_is_queued_or_retried_until_they_unsubscribe() {
    let rig = Rig::new();
    let queue = rig.open();
    let told: Arc<Mutex<usize>> = Arc::default();
    let counter = told.clone();
    let unsubscribe = queue.on_pending(Arc::new(move || *counter.lock().unwrap() += 1));

    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    assert_eq!(*told.lock().unwrap(), 1);

    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Error), error_msg: Some("boom".into()), ..JobUpdate::default() });
    assert_eq!(*told.lock().unwrap(), 1);
    queue.retry_job(&id);
    assert_eq!(*told.lock().unwrap(), 2);

    unsubscribe();
    queue.enqueue("/media/b.mkv", EnqueueOptions::default());
    assert_eq!(*told.lock().unwrap(), 2);
}

#[test]
fn has_active_job_matches_only_in_flight_jobs_for_the_same_path_honouring_connection_id() {
    let rig = Rig::new();
    let queue = rig.open();
    let source = "/media/movie.mkv";
    let id = queue.enqueue(source, copy("conn-1"));

    assert!(queue.has_active_job(source, Some("conn-1")));
    assert!(queue.has_active_job(source, None), "no connection matches a job of any connection");
    assert!(!queue.has_active_job(source, Some("conn-2")));
    assert!(!queue.has_active_job("/media/other.mkv", Some("conn-1")));

    queue.update_job(&id, status_update(JobStatus::Transferring));
    assert!(queue.has_active_job(source, Some("conn-1")));

    queue.update_job(&id, status_update(JobStatus::Done));
    assert!(!queue.has_active_job(source, Some("conn-1")));
    assert!(!queue.has_active_job(source, None));
}

#[test]
fn has_active_job_does_not_treat_an_error_job_as_active() {
    let rig = Rig::new();
    let queue = rig.open();
    let source = "/media/failed.mkv";
    let id = queue.enqueue(source, copy("conn-1"));
    queue.update_job(&id, status_update(JobStatus::Error));

    assert!(!queue.has_active_job(source, Some("conn-1")));
    assert!(!queue.has_active_job(source, None));
}

#[test]
fn should_skip_on_rescan_skips_pending_transferring_and_done_but_re_detects_error() {
    let rig = Rig::new();
    let queue = rig.open();
    queue.enqueue("/media/pending.mkv", copy("conn-1"));
    let transferring = queue.enqueue("/media/transferring.mkv", copy("conn-1"));
    let done = queue.enqueue("/media/done.mkv", copy("conn-1"));
    let error = queue.enqueue("/media/error.mkv", copy("conn-1"));
    queue.update_job(&transferring, status_update(JobStatus::Transferring));
    queue.update_job(&done, status_update(JobStatus::Done));
    queue.update_job(&error, status_update(JobStatus::Error));

    assert!(queue.should_skip_on_rescan("/media/pending.mkv", Some("conn-1")));
    assert!(queue.should_skip_on_rescan("/media/transferring.mkv", Some("conn-1")));
    assert!(queue.should_skip_on_rescan("/media/done.mkv", Some("conn-1")));
    assert!(!queue.should_skip_on_rescan("/media/error.mkv", Some("conn-1")), "a failed file is detected again");
}

#[test]
fn should_skip_on_rescan_honours_connection_id_a_mismatch_does_not_skip_and_none_matches_on_path_alone() {
    let rig = Rig::new();
    let queue = rig.open();
    let source = "/media/pending.mkv";
    queue.enqueue(source, copy("conn-1"));

    assert!(!queue.should_skip_on_rescan(source, Some("conn-2")));
    assert!(queue.should_skip_on_rescan(source, None));
    assert!(!queue.should_skip_on_rescan("/media/other.mkv", None));
}

#[test]
fn crash_recovery_re_queues_interrupted_transferring_jobs_preserves_done_warns_and_re_persists() {
    let rig = Rig::new();
    rig.write_raw(
        &json!({
            "jobs": [
                { "id": "job-transferring", "srcPath": "/media/t.mkv", "filename": "t.mkv", "status": "TRANSFERRING", "createdAt": 100 },
                { "id": "job-pending", "srcPath": "/media/p.mkv", "filename": "p.mkv", "status": "PENDING", "createdAt": 200 },
                { "id": "job-done", "srcPath": "/media/d.mkv", "filename": "d.mkv", "status": "DONE", "createdAt": 300 },
            ],
            "lifetimeCompleted": 5,
        })
        .to_string(),
    );

    let queue = rig.open();

    assert_eq!(queue.get_next_pending(&|_| true).unwrap().id, "job-transferring");
    // The recovery itself is persisted: nothing else has written yet.
    rig.pass(&queue, PERSIST_DEBOUNCE_MS);
    let recovered = rig.on_disk();
    let transferring = recovered["jobs"].as_array().unwrap().iter().find(|job| job["id"] == "job-transferring").unwrap();
    assert_eq!(transferring["status"], "PENDING");
    assert!(!recovered["jobs"].as_array().unwrap().iter().any(|job| job["status"] == "TRANSFERRING"));
    assert_eq!(find(&queue, "job-done").status, JobStatus::Done);

    let mut dequeued = Vec::new();
    while let Some(next) = queue.get_next_pending(&|_| true) {
        dequeued.push(next.id.clone());
        queue.update_job(&next.id, status_update(JobStatus::Done));
    }
    assert_eq!(dequeued, vec!["job-transferring", "job-pending"]);
    assert!(rig.warnings().iter().any(|line| line.contains("Recovered 1 interrupted")), "{:?}", rig.warnings());
}

#[test]
fn update_job_target_rel_path_persists_so_a_retry_after_a_crash_resumes_the_same_remote_target() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/movie.mkv", copy("conn-1"));

    queue.update_job(&id, JobUpdate { target_rel_path: Some("movie (1).mkv".into()), ..JobUpdate::default() });
    rig.pass(&queue, PERSIST_DEBOUNCE_MS);
    let stored = rig.on_disk()["jobs"].as_array().unwrap().iter().find(|job| job["id"] == id.as_str()).cloned().unwrap();
    assert_eq!(stored["targetRelPath"], "movie (1).mkv");

    let reloaded = rig.open();
    assert_eq!(find(&reloaded, &id).target_rel_path.as_deref(), Some("movie (1).mkv"));
}

#[test]
fn resilient_load_starts_with_an_empty_queue_when_no_file_exists() {
    let rig = Rig::new();
    let queue = rig.open();
    assert!(queue.list_jobs().is_empty());
    assert!(queue.get_next_pending(&|_| true).is_none());
}

#[test]
fn resilient_load_starts_with_an_empty_queue_on_corrupt_json_without_panicking() {
    let rig = Rig::new();
    rig.write_raw("{oops");
    let queue = rig.open();
    assert!(queue.list_jobs().is_empty());
}

#[test]
fn lifetime_completed_increments_once_per_done_transition_and_is_idempotent_for_repeat_done() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());

    assert_eq!(queue.lifetime_completed(), 0);
    queue.update_job(&id, status_update(JobStatus::Done));
    assert_eq!(queue.lifetime_completed(), 1);
    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Done), progress: Some(100.0), ..JobUpdate::default() });
    assert_eq!(queue.lifetime_completed(), 1);
}

#[test]
fn lifetime_completed_survives_clear_done() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, status_update(JobStatus::Done));

    queue.clear_done();
    assert!(queue.list_jobs().is_empty());
    assert_eq!(queue.lifetime_completed(), 1);
}

#[test]
fn lifetime_completed_round_trips_through_a_restart() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, status_update(JobStatus::Done));
    queue.clear_done();
    rig.pass(&queue, PERSIST_DEBOUNCE_MS);

    assert_eq!(rig.open().lifetime_completed(), 1);
}

#[test]
fn reduce_lifetime_completed_floors_fractions_clamps_at_zero_ignores_non_finite_input() {
    let rig = Rig::new();
    let queue = rig.open();
    for name in ["a", "b"] {
        let id = queue.enqueue(&format!("/media/{name}.mkv"), EnqueueOptions::default());
        queue.update_job(&id, status_update(JobStatus::Done));
    }
    assert_eq!(queue.lifetime_completed(), 2);

    assert_eq!(queue.reduce_lifetime_completed(1.9), 1);
    assert_eq!(queue.reduce_lifetime_completed(f64::INFINITY), 1);
    assert_eq!(queue.reduce_lifetime_completed(f64::NAN), 1);
    assert_eq!(queue.reduce_lifetime_completed(-4.0), 1);
    assert_eq!(queue.reduce_lifetime_completed(10.0), 0);
}

#[test]
fn retry_job_resets_an_error_job_to_pending_and_bumps_the_retry_count() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(
        &id,
        JobUpdate {
            status: Some(JobStatus::Error),
            progress: Some(60.0),
            error_msg: Some("boom".into()),
            error_at: Some(Some(1234)),
            ..JobUpdate::default()
        },
    );

    queue.retry_job(&id);

    let job = find(&queue, &id);
    assert_eq!(job.status, JobStatus::Pending);
    assert_eq!(job.progress, 0.0);
    assert_eq!(job.error_msg, "");
    assert_eq!(job.error_at, None);
    assert_eq!(job.retries, 1);
}

#[test]
fn remove_job_removes_an_error_job_but_leaves_pending_transferring_and_done_untouched() {
    let rig = Rig::new();
    let queue = rig.open();
    let pending = queue.enqueue("/media/pending.mkv", EnqueueOptions::default());
    let transferring = queue.enqueue("/media/transferring.mkv", EnqueueOptions::default());
    let done = queue.enqueue("/media/done.mkv", EnqueueOptions::default());
    let error = queue.enqueue("/media/error.mkv", EnqueueOptions::default());
    queue.update_job(&transferring, status_update(JobStatus::Transferring));
    queue.update_job(&done, status_update(JobStatus::Done));
    queue.update_job(&error, status_update(JobStatus::Error));

    queue.remove_job(&pending);
    queue.remove_job(&transferring);
    queue.remove_job(&done);
    assert_eq!(ids_of(&queue), sorted(vec![pending, transferring, done, error.clone()]));

    queue.remove_job(&error);
    assert!(!queue.list_jobs().iter().any(|job| job.id == error));
    assert_eq!(queue.list_jobs().len(), 3);
}

#[test]
fn clear_done_removes_exactly_the_done_jobs() {
    let rig = Rig::new();
    let queue = rig.open();
    let pending = queue.enqueue("/media/pending.mkv", EnqueueOptions::default());
    let done_one = queue.enqueue("/media/done1.mkv", EnqueueOptions::default());
    let done_two = queue.enqueue("/media/done2.mkv", EnqueueOptions::default());
    let error = queue.enqueue("/media/error.mkv", EnqueueOptions::default());
    queue.update_job(&done_one, status_update(JobStatus::Done));
    queue.update_job(&done_two, status_update(JobStatus::Done));
    queue.update_job(&error, status_update(JobStatus::Error));

    queue.clear_done();

    assert_eq!(ids_of(&queue), sorted(vec![pending, error]));
}

#[test]
fn clear_stale_removes_pending_and_error_jobs_whose_file_is_gone_keeps_transferring_and_done() {
    let rig = Rig::new();
    let queue = rig.open();
    let pending_gone = queue.enqueue("/media/pending-gone.mkv", EnqueueOptions::default());
    let error_gone = queue.enqueue("/media/error-gone.mkv", EnqueueOptions::default());
    let transferring_gone = queue.enqueue("/media/transferring-gone.mkv", EnqueueOptions::default());
    let done_gone = queue.enqueue("/media/done-gone.mkv", EnqueueOptions::default());
    queue.update_job(&error_gone, status_update(JobStatus::Error));
    queue.update_job(&transferring_gone, status_update(JobStatus::Transferring));
    queue.update_job(&done_gone, status_update(JobStatus::Done));

    let removed = queue.clear_stale(&|_| false);

    assert_eq!(sorted(removed), sorted(vec![pending_gone, error_gone]));
    assert_eq!(ids_of(&queue), sorted(vec![transferring_gone, done_gone]));
}

#[test]
fn clear_stale_removes_nothing_and_returns_nothing_when_all_files_still_exist() {
    let rig = Rig::new();
    let queue = rig.open();
    queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.enqueue("/media/b.mkv", EnqueueOptions::default());

    assert!(queue.clear_stale(&|_| true).is_empty());
    assert_eq!(queue.list_jobs().len(), 2);
}

#[test]
fn persist_debounce_coalesces_rapid_mutations_into_a_single_delayed_write_of_the_final_state() {
    let rig = Rig::new();
    let queue = rig.open();

    let first = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.enqueue("/media/b.mkv", EnqueueOptions::default());
    let third = queue.enqueue("/media/c.mkv", EnqueueOptions::default());
    queue.update_job(&first, status_update(JobStatus::Done));

    rig.pass(&queue, PERSIST_DEBOUNCE_MS - 1);
    assert!(!rig.file_exists(), "nothing is written until the window closes");

    rig.pass(&queue, 1);
    assert!(rig.file_exists());
    let stored = rig.on_disk();
    assert_eq!(stored["jobs"].as_array().unwrap().len(), 3);
    assert_eq!(stored["lifetimeCompleted"], 1);
    assert_eq!(stored["jobs"].as_array().unwrap().iter().find(|job| job["id"] == first.as_str()).unwrap()["status"], "DONE");
    assert!(stored["jobs"].as_array().unwrap().iter().any(|job| job["id"] == third.as_str()));
    assert_eq!(queue.write_count(), 1);

    fs::remove_file(rig.file()).unwrap();
    rig.pass(&queue, 1_000);
    assert!(!rig.file_exists(), "no second write recreates it");
    assert_eq!(queue.write_count(), 1);
}

#[test]
fn flush_on_quit_writes_the_pending_state_immediately() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, status_update(JobStatus::Done));
    assert!(!rig.file_exists());

    queue.flush();

    assert!(rig.file_exists());
    let stored = rig.on_disk();
    assert_eq!(stored["lifetimeCompleted"], 1);
    assert_eq!(stored["jobs"].as_array().unwrap().iter().find(|job| job["id"] == id.as_str()).unwrap()["status"], "DONE");
}

#[test]
fn flush_with_nothing_changed_writes_nothing() {
    let rig = Rig::new();
    let queue = rig.open();
    queue.flush();
    assert!(!rig.file_exists());
    assert_eq!(queue.write_count(), 0);
}

#[test]
fn writes_through_a_tmp_file_renamed_over_the_real_one() {
    let rig = Rig::new();
    let queue = rig.open();
    queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.flush();

    assert!(rig.file_exists());
    assert!(!rig.dir.path().join("queue.json.tmp").exists());
}

#[test]
fn update_job_is_a_silent_no_op_for_an_unknown_id_and_does_not_touch_the_counter() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());

    queue.update_job("does-not-exist", status_update(JobStatus::Done));

    assert_eq!(queue.lifetime_completed(), 0);
    assert_eq!(find(&queue, &id).status, JobStatus::Pending);
}

#[test]
fn update_job_writes_only_the_passed_fields_and_leaves_the_rest_intact() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/a.mkv", copy("conn-1"));
    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Error), error_msg: Some("boom".into()), ..JobUpdate::default() });

    queue.update_job(&id, JobUpdate { progress: Some(50.0), ..JobUpdate::default() });

    let job = find(&queue, &id);
    assert_eq!(job.progress, 50.0);
    assert_eq!(job.status, JobStatus::Error);
    assert_eq!(job.error_msg, "boom");
    assert_eq!(job.connection_id.as_deref(), Some("conn-1"));
    assert_eq!(job.src_path, "/media/a.mkv", "the source path is out of reach of an update");
}

// ---------------------------------------------------------------------------
// clear_done tombstones
// ---------------------------------------------------------------------------

fn done_and_cleared(queue: &JobQueue, source: &str, connection: &str) {
    let id = queue.enqueue(source, copy(connection));
    queue.update_job(&id, status_update(JobStatus::Done));
    queue.clear_done();
}

#[test]
fn clear_done_tombstones_should_skip_on_rescan_returns_true_for_a_path_cleared_after_completion() {
    let rig = Rig::new();
    let queue = rig.open();
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");

    assert!(queue.should_skip_on_rescan("/media/movie.mkv", Some("conn-1")));
}

#[test]
fn clear_done_tombstones_scope_the_tombstone_to_its_connection_id() {
    let rig = Rig::new();
    let queue = rig.open();
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");

    assert!(queue.should_skip_on_rescan("/media/movie.mkv", Some("conn-1")));
    assert!(!queue.should_skip_on_rescan("/media/movie.mkv", Some("conn-2")));
}

#[test]
fn clear_done_tombstones_do_not_tombstone_error_jobs_removed_by_clear_stale_so_the_file_is_re_detected() {
    let rig = Rig::new();
    let queue = rig.open();
    let id = queue.enqueue("/media/failed.mkv", copy("conn-1"));
    queue.update_job(&id, status_update(JobStatus::Error));

    queue.clear_stale(&|_| false);

    assert!(!queue.should_skip_on_rescan("/media/failed.mkv", Some("conn-1")));
}

#[test]
fn clear_done_tombstones_dedupe_repeated_clears_of_the_same_path_and_connection_into_a_single_tombstone() {
    let rig = Rig::new();
    let queue = rig.open();
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");

    rig.pass(&queue, PERSIST_DEBOUNCE_MS);
    let cleared = rig.on_disk()["cleared"].as_array().unwrap().clone();
    let matches = cleared.iter().filter(|entry| entry["srcPath"] == "/media/movie.mkv" && entry["connectionId"] == "conn-1").count();
    assert_eq!(matches, 1);
}

#[test]
fn clear_done_tombstones_cap_the_list_at_max_cleared_entries_keeping_the_newest() {
    let rig = Rig::new();
    let seeded: Vec<Value> = (0..MAX_CLEARED_ENTRIES)
        .map(|index| json!({ "srcPath": format!("/media/seed{index}.mkv"), "connectionId": null, "clearedAt": index }))
        .collect();
    rig.write_raw(
        &json!({
            "jobs": [{ "id": "new-done", "srcPath": "/media/new.mkv", "filename": "new.mkv", "status": "DONE", "createdAt": 1, "connectionId": null }],
            "cleared": seeded,
        })
        .to_string(),
    );

    let queue = rig.open();
    queue.clear_done();
    rig.pass(&queue, PERSIST_DEBOUNCE_MS);

    let cleared = rig.on_disk()["cleared"].as_array().unwrap().clone();
    assert_eq!(cleared.len(), MAX_CLEARED_ENTRIES);
    assert!(!cleared.iter().any(|entry| entry["srcPath"] == "/media/seed0.mkv"));
    assert!(cleared.iter().any(|entry| entry["srcPath"] == "/media/new.mkv"));
}

#[test]
fn clear_done_tombstones_survive_clear_done_and_a_store_reload() {
    let rig = Rig::new();
    let queue = rig.open();
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");
    rig.pass(&queue, PERSIST_DEBOUNCE_MS);

    assert!(rig.open().should_skip_on_rescan("/media/movie.mkv", Some("conn-1")));
}

#[test]
fn clear_done_tombstones_do_not_block_a_manual_re_upload_enqueue_never_consults_them() {
    let rig = Rig::new();
    let queue = rig.open();
    done_and_cleared(&queue, "/media/movie.mkv", "conn-1");

    let manual = queue.enqueue("/media/movie.mkv", copy("conn-1"));

    assert_eq!(find(&queue, &manual).status, JobStatus::Pending);
}

#[test]
fn legacy_file_migration_loads_a_bare_array_queue_json_and_seeds_the_counter_from_done_jobs() {
    let rig = Rig::new();
    rig.write_raw(
        &json!([
            { "id": "legacy-done", "srcPath": "/media/x.mkv", "filename": "x.mkv", "status": "DONE", "createdAt": 100 },
            { "id": "legacy-pending", "srcPath": "/media/y.mkv", "filename": "y.mkv", "status": "PENDING", "createdAt": 200 },
        ])
        .to_string(),
    );

    let queue = rig.open();

    assert_eq!(ids_of(&queue), vec!["legacy-done", "legacy-pending"]);
    assert_eq!(queue.lifetime_completed(), 1);
    assert_eq!(queue.get_next_pending(&|_| true).unwrap().id, "legacy-pending");
}

// ---------------------------------------------------------------------------
// queue-data.test.js
// ---------------------------------------------------------------------------

fn job_value(id: &str, status: &str) -> Value {
    json!({ "id": id, "srcPath": format!("/media/{id}.mkv"), "filename": format!("{id}.mkv"), "status": status })
}

fn empty_state() -> QueueData {
    QueueData::default()
}

#[test]
fn normalize_returns_empty_state_for_null_and_garbage() {
    for garbage in [Value::Null, json!(42), json!("text"), json!(true)] {
        assert_eq!(normalize_queue_data(&garbage), empty_state(), "{garbage}");
    }
}

#[test]
fn normalize_migrates_a_legacy_bare_array_file_seeding_the_counter_from_existing_done_jobs() {
    let legacy = json!([job_value("1", "DONE"), job_value("2", "PENDING"), job_value("3", "DONE")]);
    let out = normalize_queue_data(&legacy);
    assert_eq!(out.jobs.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(), vec!["1", "2", "3"]);
    assert_eq!(out.lifetime_completed, 2);
}

#[test]
fn normalize_reads_the_new_wrapped_shape() {
    let wrapped = json!({ "jobs": [job_value("1", "PENDING")], "lifetimeCompleted": 17 });
    let out = normalize_queue_data(&wrapped);
    assert_eq!(out.jobs.len(), 1);
    assert_eq!(out.lifetime_completed, 17);
}

#[test]
fn normalize_seeds_lifetime_completed_from_done_jobs_when_the_wrapper_lacks_the_counter() {
    let out = normalize_queue_data(&json!({ "jobs": [job_value("1", "DONE")] }));
    assert_eq!(out.lifetime_completed, 1);
}

#[test]
fn normalize_never_lets_the_counter_go_below_the_current_done_count() {
    let out = normalize_queue_data(&json!({ "jobs": [job_value("1", "DONE"), job_value("2", "DONE")], "lifetimeCompleted": 1 }));
    assert_eq!(out.lifetime_completed, 2);
}

#[test]
fn normalize_coerces_a_non_array_jobs_field_to_an_empty_array() {
    let out = normalize_queue_data(&json!({ "jobs": "nope", "lifetimeCompleted": 5 }));
    assert_eq!(out, QueueData { jobs: vec![], lifetime_completed: 5, cleared: vec![] });
}

#[test]
fn normalize_drops_a_job_entry_that_cannot_be_read_instead_of_failing_the_load() {
    let out = normalize_queue_data(&json!({
        "jobs": ["text", { "id": "no-source", "status": "PENDING" }, { "id": "bad-status", "srcPath": "/m/x.mkv", "status": "WEIRD" }, job_value("ok", "PENDING")],
    }));
    assert_eq!(out.jobs.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(), vec!["ok"]);
}

#[test]
fn cleared_tombstones_return_an_empty_list_for_the_empty_and_garbage_case() {
    assert!(normalize_queue_data(&Value::Null).cleared.is_empty());
    assert!(normalize_queue_data(&json!(42)).cleared.is_empty());
}

#[test]
fn cleared_tombstones_are_empty_for_a_legacy_bare_array_file() {
    assert!(normalize_queue_data(&json!([job_value("1", "DONE"), job_value("2", "PENDING")])).cleared.is_empty());
}

#[test]
fn cleared_tombstones_parse_the_wrapped_object_list_into_entries() {
    let wrapped = json!({
        "jobs": [],
        "lifetimeCompleted": 0,
        "cleared": [
            { "srcPath": "/media/a.mkv", "connectionId": "conn-1", "clearedAt": 100 },
            { "srcPath": "/media/b.mkv", "connectionId": null, "clearedAt": 200 },
        ],
    });
    assert_eq!(
        normalize_queue_data(&wrapped).cleared,
        vec![
            ClearedEntry { src_path: "/media/a.mkv".into(), connection_id: Some("conn-1".into()), cleared_at: 100 },
            ClearedEntry { src_path: "/media/b.mkv".into(), connection_id: None, cleared_at: 200 },
        ]
    );
}

#[test]
fn cleared_tombstones_drop_malformed_entries_instead_of_failing() {
    let wrapped = json!({
        "jobs": [],
        "cleared": [
            "not-an-object",
            { "connectionId": "conn-1", "clearedAt": 100 },
            { "srcPath": "", "connectionId": "conn-1", "clearedAt": 100 },
            { "srcPath": "/media/valid.mkv", "connectionId": "conn-1", "clearedAt": 100 },
        ],
    });
    assert_eq!(
        normalize_queue_data(&wrapped).cleared,
        vec![ClearedEntry { src_path: "/media/valid.mkv".into(), connection_id: Some("conn-1".into()), cleared_at: 100 }]
    );
}

#[test]
fn cleared_tombstones_treat_a_non_array_field_as_an_empty_list() {
    assert!(normalize_queue_data(&json!({ "jobs": [], "cleared": "nope" })).cleared.is_empty());
    assert!(normalize_queue_data(&json!({ "jobs": [], "cleared": { "srcPath": "/media/a.mkv" } })).cleared.is_empty());
}

#[test]
fn cleared_tombstones_cap_the_list_at_max_cleared_entries_keeping_the_newest() {
    let over_cap: Vec<Value> = (0..MAX_CLEARED_ENTRIES + 5)
        .map(|index| json!({ "srcPath": format!("/media/f{index}.mkv"), "connectionId": null, "clearedAt": index }))
        .collect();
    let out = normalize_queue_data(&json!({ "jobs": [], "cleared": over_cap }));
    assert_eq!(out.cleared.len(), MAX_CLEARED_ENTRIES);
    assert_eq!(out.cleared[0].src_path, "/media/f5.mkv");
    assert_eq!(out.cleared.last().unwrap().src_path, format!("/media/f{}.mkv", MAX_CLEARED_ENTRIES + 4));
}

// ---------------------------------------------------------------------------
// compatibility with the file Electron wrote and reads
// ---------------------------------------------------------------------------

fn fixture_path(rig: &Rig) -> &Path {
    rig.dir.path()
}

#[test]
fn loads_the_queue_json_electron_wrote_and_keeps_its_pending_jobs() {
    let rig = Rig::new();
    rig.write_raw(FIXTURE);
    let _ = fixture_path(&rig);

    let queue = rig.open();

    let jobs = queue.list_jobs();
    assert_eq!(jobs.len(), 4);
    let pending = find(&queue, "0b9f3c1e-7a52-4d0e-9d66-5d1f6a8c2b01");
    assert_eq!((pending.status, pending.filename.as_str(), pending.rel_path.as_str()), (JobStatus::Pending, "ep1.mkv", "Shows/Season 1/ep1.mkv"));
    assert_eq!(pending.src_path, "C:\\Media\\Shows\\Season 1\\ep1.mkv");
    assert_eq!((pending.size, pending.connection_id.as_deref(), pending.created_at), (Some(734_003_200), Some("conn-1"), 1_790_000_000_000));
    assert_eq!(queue.lifetime_completed(), 12);
    assert!(queue.should_skip_on_rescan("C:\\Media\\old\\gone.mkv", Some("conn-1")), "the tombstone is read");
}

#[test]
fn the_interrupted_transfer_of_the_electron_file_comes_back_pending_with_its_resumed_target() {
    let rig = Rig::new();
    rig.write_raw(FIXTURE);

    let queue = rig.open();

    let resumed = find(&queue, "6c2a9d54-1e8b-4f3a-8a07-3b9e5c7d1f02");
    assert_eq!(resumed.status, JobStatus::Pending);
    assert_eq!(resumed.target_rel_path.as_deref(), Some("Shows/Season 1/ep2 (1).mkv"));
    assert_eq!((resumed.operation.as_str(), resumed.retries), ("move", 1));
    assert!(rig.warnings().iter().any(|line| line.contains("Recovered 1 interrupted")));
    // Oldest first: the pending job, then the resumed one.
    assert_eq!(queue.get_next_pending(&|_| true).unwrap().id, "0b9f3c1e-7a52-4d0e-9d66-5d1f6a8c2b01");
}

#[test]
fn keeps_the_done_and_error_jobs_of_the_electron_file_as_they_were() {
    let rig = Rig::new();
    rig.write_raw(FIXTURE);

    let queue = rig.open();

    let done = find(&queue, "d41e7b88-93c6-4a5d-b2f1-7e0a4c6d8e03");
    assert_eq!((done.status, done.remote_dest.as_deref(), done.progress), (JobStatus::Done, Some("/mnt/user/media/dropped"), 1.0));
    let failed = find(&queue, "a85f2c13-6d7e-4b90-9c24-1f3e8a5b7c04");
    assert_eq!((failed.status, failed.error_msg.as_str(), failed.error_at, failed.size, failed.connection_id.clone()), (JobStatus::Error, "Permission denied", Some(1_790_000_003_500), None, None));
}

#[test]
fn the_rust_writer_produces_the_shape_the_electron_reader_expects() {
    let rig = Rig::new();
    rig.write_raw(FIXTURE);
    let queue = rig.open();
    queue.enqueue("/media/new.mkv", copy("conn-1"));
    queue.flush();

    let written = rig.on_disk();
    let top: Vec<&str> = written.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(top, vec!["jobs", "lifetimeCompleted", "cleared"]);
    assert_eq!(written["lifetimeCompleted"], 12);
    let jobs = written["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 5);
    let pending = jobs.iter().find(|job| job["id"] == "0b9f3c1e-7a52-4d0e-9d66-5d1f6a8c2b01").unwrap();
    let keys: Vec<&str> = pending.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["id", "srcPath", "filename", "relPath", "size", "status", "progress", "errorMsg", "errorAt", "operation", "connectionId", "remoteDest", "retries", "createdAt"]
    );
    assert_eq!(pending["errorAt"], Value::Null);
    assert_eq!(pending["remoteDest"], Value::Null);
    assert_eq!(pending["status"], "PENDING");
    let cleared = &written["cleared"][0];
    assert_eq!((cleared["srcPath"].as_str(), cleared["connectionId"].as_str(), cleared["clearedAt"].as_i64()), (Some("C:\\Media\\old\\gone.mkv"), Some("conn-1"), Some(1_789_000_000_000)));
}

#[test]
fn the_rust_writer_adds_target_rel_path_only_to_jobs_that_have_one() {
    let rig = Rig::new();
    let queue = rig.open();
    let plain = queue.enqueue("/media/plain.mkv", EnqueueOptions::default());
    let resumed = queue.enqueue("/media/resumed.mkv", EnqueueOptions::default());
    queue.update_job(&resumed, JobUpdate { target_rel_path: Some("resumed (1).mkv".into()), ..JobUpdate::default() });
    queue.flush();

    let written = rig.on_disk();
    let by_id = |id: &str| written["jobs"].as_array().unwrap().iter().find(|job| job["id"] == id).unwrap().clone();
    assert!(by_id(&plain).get("targetRelPath").is_none());
    assert_eq!(by_id(&resumed)["targetRelPath"], "resumed (1).mkv");
}

#[test]
fn the_rust_writer_pretty_prints_with_two_spaces_like_the_electron_writer() {
    let rig = Rig::new();
    let queue = rig.open();
    queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.flush();

    let text = fs::read_to_string(rig.file()).unwrap();
    assert!(text.starts_with("{\n  \"jobs\": [\n    {\n      \"id\": "), "{}", &text[..text.len().min(80)]);
}

#[test]
fn queue_file_value_round_trips_what_normalize_reads() {
    let loaded = normalize_queue_data(&serde_json::from_str(FIXTURE).unwrap());
    let rewritten = queue_file_value(&loaded);
    assert_eq!(normalize_queue_data(&rewritten), loaded);
    assert_eq!(rewritten["lifetimeCompleted"], 12);
}

#[test]
fn queue_file_is_queue_json_inside_the_user_data_folder() {
    assert_eq!(queue_file(Path::new("/data/WinRaid")), Path::new("/data/WinRaid").join("queue.json"));
}

#[test]
fn keeps_every_job_of_the_electron_file_across_a_rust_restart() {
    let rig = Rig::new();
    rig.write_raw(FIXTURE);
    let queue = rig.open();
    queue.flush();

    let restarted = rig.open();
    assert_eq!(restarted.list_jobs().len(), 4);
    assert_eq!(restarted.lifetime_completed(), 12);
}
