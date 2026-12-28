//! The engine's wiring, pinned alone over an in-memory queue and a scripted
//! backend (the Rust twin of `engine.test.js`, `engine.activity-route`,
//! `engine.connections`, `engine.delete-safety`, `engine.duplicates`,
//! `engine.local-delete`, `engine.resilience` and `app-engine.test.js`).
//! The contract suite (`transfer_contract.rs`) covers the same rules end to end;
//! these tests keep the decisions visible one at a time.
//!
//! Time is the manual clock: `advance` moves it and polls the engine, the way
//! the 800 ms tick of the app does.

mod transfer_common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;
use transfer_common::scripted::*;
use transfer_common::*;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::transfer::backend::TransferOutcome;
use winraid_lib::transfer::engine::{CancelReply, EngineEvent};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::feed::ProgressTick;
use winraid_lib::transfer::pool::IDLE_CLOSE_MS;
use winraid_lib::transfer::queue::{JobUpdate, QueueStore};
use winraid_lib::transfer::queue_data::{Job, JobStatus};

fn job(id: &str, name: &str) -> Job {
    job_fixture(id, &format!("C:\\watch\\{name}"), name, "conn-1")
}

fn nas(extra: Value) -> Value {
    sftp_connection("conn-1", extra)
}

fn rig_with(extra: Value, jobs: Vec<Job>) -> ScriptedEngine {
    ScriptedEngine::new(jobs, vec![nas(extra)])
}

fn started_ids(rig: &ScriptedEngine) -> Vec<String> {
    rig.events().into_iter().filter_map(|event| if let EngineEvent::Started { job } = event { Some(job.id) } else { None }).collect()
}

// ---------------------------------------------------------------------------
// pause and resume
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pause_resume_does_not_dequeue_when_paused() {
    let rig = rig_with(json!({}), vec![]);
    rig.engine.start();
    rig.engine.pause();
    let before = rig.queue.next_calls();
    rig.advance(2_000).await;
    assert_eq!(rig.queue.next_calls(), before);
}

#[tokio::test]
async fn pause_resume_resumes_dequeuing_after_resume() {
    let rig = rig_with(json!({}), vec![]);
    rig.engine.start();
    rig.engine.pause();
    rig.advance(2_000).await;
    let paused_calls = rig.queue.next_calls();
    rig.engine.resume();
    rig.advance(1_000).await;
    assert!(rig.queue.next_calls() > paused_calls);
}

#[tokio::test]
async fn pause_resume_never_asks_the_store_for_more_work_while_paused_with_a_job_still_running() {
    let rig = rig_with(json!({}), vec![job("job-1", "test.txt")]);
    rig.factory.hang_next();
    rig.engine.start();
    rig.settle().await;
    let calls_before_pause = rig.queue.next_calls();
    assert!(calls_before_pause > 0);

    rig.engine.pause();
    rig.advance(2_000).await;
    assert_eq!(rig.queue.next_calls(), calls_before_pause);
}

#[tokio::test]
async fn stop_reports_not_running_and_start_reports_running() {
    let rig = rig_with(json!({}), vec![]);
    assert!(!rig.engine.is_running());
    rig.engine.start();
    assert!(rig.engine.is_running());
    rig.engine.stop();
    assert!(!rig.engine.is_running());
}

// ---------------------------------------------------------------------------
// markDone convergence
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mark_done_convergence_emits_the_jobs_real_state_instead_of_writing_done_when_the_store_already_marked_it_error() {
    let rig = rig_with(json!({}), vec![job("job-1", "movie.mkv")]);
    let queue = rig.queue.clone();
    rig.factory.script_next(move |_call| async move {
        // The user cancelled while the upload was in flight.
        queue.update_job("job-1", JobUpdate { status: Some(JobStatus::Error), error_msg: Some("Cancelled".into()), ..JobUpdate::default() });
        Ok(TransferOutcome::default())
    });
    rig.engine.start();
    rig.advance(1_000).await;

    assert!(!rig.queue.statuses_written().contains(&JobStatus::Done));
    let after = rig
        .events()
        .into_iter()
        .find_map(|event| if let EngineEvent::CancelledAfterTransfer { job, .. } = event { Some(job) } else { None })
        .expect("the engine reports the job as it really is");
    assert_eq!((after.status, after.error_msg.as_str()), (JobStatus::Error, "Cancelled"));
    assert!(!rig.events().iter().any(|event| matches!(event, EngineEvent::Done { .. })));
}

// ---------------------------------------------------------------------------
// the upload activity route
// ---------------------------------------------------------------------------

async fn activity_entry_for(operation: &str, mut queued: Job) -> Value {
    queued.connection_id = Some("conn-1".into());
    let rig = rig_with(json!({ "operation": operation }), vec![queued]);
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(rig.factory.call_count(), 1);
    rig.activity().into_iter().find(|entry| entry["level"] == "info").expect("an info entry")
}

fn dropped(src: &str, name: &str, rel: &str, dest: Option<&str>) -> Job {
    let mut queued = job_fixture("job-1", src, rel, "conn-1");
    queued.filename = name.to_string();
    queued.remote_dest = dest.map(str::to_string);
    queued
}

#[tokio::test]
async fn opens_the_drop_folder_for_a_dropped_file_move_connection() {
    let entry = activity_entry_for("move", dropped("C:\\Users\\me\\Desktop\\movie.mkv", "movie.mkv", "movie.mkv", Some("/media/inbox"))).await;
    assert_eq!(entry["nav"], json!({ "kind": "remote", "path": "/media/inbox", "highlight": "movie.mkv" }));
    assert_eq!(entry["detail"], "/media/inbox");
}

#[tokio::test]
async fn opens_the_drop_folder_for_a_dropped_file_copy_connection() {
    let entry = activity_entry_for("copy", dropped("C:\\Users\\me\\Desktop\\movie.mkv", "movie.mkv", "movie.mkv", Some("/media/inbox"))).await;
    assert_eq!(entry["nav"], json!({ "kind": "remote", "path": "/media/inbox", "highlight": "movie.mkv" }));
    assert_eq!(entry["detail"], "/media/inbox");
}

#[tokio::test]
async fn opens_the_dropped_folders_own_subfolder_for_a_file_inside_a_dropped_folder() {
    let entry = activity_entry_for("move", dropped("C:\\Users\\me\\Desktop\\Photos\\a.jpg", "a.jpg", "Photos/a.jpg", Some("/media/inbox"))).await;
    assert_eq!(entry["nav"], json!({ "kind": "remote", "path": "/media/inbox/Photos", "highlight": "a.jpg" }));
}

#[tokio::test]
async fn opens_the_connections_remote_folder_for_a_watched_file() {
    let entry = activity_entry_for("move", dropped("C:\\watch\\sub\\movie.mkv", "movie.mkv", "sub/movie.mkv", None)).await;
    assert_eq!(entry["nav"], json!({ "kind": "remote", "path": "/backups/sub", "highlight": "movie.mkv" }));
}

// ---------------------------------------------------------------------------
// the engine and its connections
// ---------------------------------------------------------------------------

#[tokio::test]
async fn closes_idle_links_on_the_poll_and_everything_on_stop() {
    let rig = rig_with(json!({}), vec![job("job-0", "f0.mkv")]);
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(rig.queue.job("job-0").status, JobStatus::Done);
    assert!(rig.factory.close_idle_calls() >= 1, "the poll asks the pool to close idle links");

    rig.advance(IDLE_CLOSE_MS).await;
    let polls_before = rig.factory.close_idle_calls();
    rig.advance(1_600).await;
    assert!(rig.factory.close_idle_calls() > polls_before);

    assert_eq!(rig.factory.close_all_calls(), 0);
    rig.engine.stop();
    assert_eq!(rig.factory.close_all_calls(), 1);
}

#[tokio::test]
async fn drops_idle_connections_when_interrupted_after_the_pc_wakes() {
    let rig = rig_with(json!({}), vec![job("job-0", "f0.mkv")]);
    rig.engine.start();
    rig.advance(1_000).await;
    let before = rig.factory.close_idle_calls();

    rig.engine.interrupt("resume from sleep");

    assert!(rig.factory.close_idle_calls() > before, "interrupt drops idle links at once");
    rig.engine.stop();
}

#[tokio::test]
async fn creates_one_backend_per_job_for_the_connection_type() {
    let rig = rig_with(json!({}), vec![job("job-0", "f0.mkv"), job("job-1", "f1.mkv")]);
    rig.engine.start();
    rig.advance(1_000).await;

    assert_eq!(rig.factory.created_for(), vec!["sftp", "sftp"]);
}

// ---------------------------------------------------------------------------
// delete safety
// ---------------------------------------------------------------------------

async fn run_one(connection_fields: Value, outcome: TransferOutcome, jobs: Vec<Job>) -> ScriptedEngine {
    let rig = rig_with(connection_fields, jobs);
    rig.factory.outcome_next(outcome);
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(rig.factory.call_count(), 1);
    rig
}

fn movie() -> Job {
    job("job-1", "movie.mkv")
}

fn skipped() -> TransferOutcome {
    TransferOutcome { skipped: true, ..TransferOutcome::default() }
}

#[tokio::test]
async fn does_not_delete_the_local_source_when_a_move_transfer_was_skipped() {
    let rig = run_one(json!({ "operation": "move" }), skipped(), vec![movie()]).await;
    assert!(rig.trash.asked().is_empty());
}

#[tokio::test]
async fn deletes_the_local_source_exactly_once_after_a_real_move_transfer() {
    let rig = run_one(json!({ "operation": "move" }), TransferOutcome::default(), vec![movie()]).await;
    assert_eq!(rig.trash.asked(), vec!["C:\\watch\\movie.mkv"]);
}

#[tokio::test]
async fn deletes_the_local_source_after_a_real_transfer_under_mirror_clean() {
    let rig = run_one(json!({ "operation": "copy", "folderMode": "mirror_clean" }), TransferOutcome::default(), vec![movie()]).await;
    assert_eq!(rig.trash.asked(), vec!["C:\\watch\\movie.mkv"]);
}

#[tokio::test]
async fn does_not_delete_the_local_source_when_a_mirror_clean_transfer_was_skipped() {
    let rig = run_one(json!({ "operation": "copy", "folderMode": "mirror_clean" }), skipped(), vec![movie()]).await;
    assert!(rig.trash.asked().is_empty());
}

#[tokio::test]
async fn deletes_the_local_source_of_a_move_job_that_resumes_its_own_upload_even_when_the_backend_skipped() {
    let mut resumed = movie();
    resumed.target_rel_path = Some("movie.mkv".into());
    let rig = run_one(json!({ "operation": "move" }), skipped(), vec![resumed]).await;
    assert_eq!(rig.trash.asked(), vec!["C:\\watch\\movie.mkv"]);
}

/// A job the store records as cancelled while its upload is in flight.
async fn run_cancelled_in_flight(connection_fields: Value, queued: Job) -> ScriptedEngine {
    let rig = rig_with(connection_fields, vec![queued]);
    let queue = rig.queue.clone();
    rig.factory.script_next(move |_call| async move {
        queue.update_job("job-1", JobUpdate { status: Some(JobStatus::Error), error_msg: Some("Cancelled".into()), ..JobUpdate::default() });
        Ok(TransferOutcome::default())
    });
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(rig.factory.call_count(), 1);
    rig
}

#[tokio::test]
async fn does_not_delete_the_local_source_when_a_move_transfer_was_cancelled_mid_flight() {
    let rig = run_cancelled_in_flight(json!({ "operation": "move" }), movie()).await;
    assert!(rig.trash.asked().is_empty());
}

#[tokio::test]
async fn does_not_delete_the_local_source_when_a_mirror_clean_transfer_was_cancelled_mid_flight() {
    let rig = run_cancelled_in_flight(json!({ "operation": "copy", "folderMode": "mirror_clean" }), movie()).await;
    assert!(rig.trash.asked().is_empty());
}

#[tokio::test]
async fn does_not_prune_empty_ancestor_directories_when_the_transfer_was_cancelled_mid_flight() {
    let watch = TempDir::new().unwrap();
    let nested = watch.path().join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let mut queued = job_fixture("job-1", &nested.join("movie.mkv").to_string_lossy(), "sub/movie.mkv", "conn-1");
    queued.filename = "movie.mkv".into();
    let rig = run_cancelled_in_flight(
        json!({ "operation": "copy", "folderMode": "mirror_clean", "localFolder": watch.path().to_string_lossy() }),
        queued,
    )
    .await;

    assert!(nested.exists(), "a cancelled job prunes nothing");
    drop(rig);
}

#[tokio::test]
async fn prunes_the_emptied_ancestor_directory_after_a_real_mirror_clean_transfer() {
    let watch = TempDir::new().unwrap();
    let nested = watch.path().join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    let mut queued = job_fixture("job-1", &nested.join("movie.mkv").to_string_lossy(), "sub/movie.mkv", "conn-1");
    queued.filename = "movie.mkv".into();
    let _rig = run_one(
        json!({ "operation": "copy", "folderMode": "mirror_clean", "localFolder": watch.path().to_string_lossy() }),
        TransferOutcome::default(),
        vec![queued],
    )
    .await;

    assert!(!nested.exists(), "the folder the file left empty is removed");
    assert!(watch.path().exists(), "the watched root never is");
}

#[tokio::test]
async fn shows_no_completion_notification_and_pushes_no_success_activity_entry_when_cancelled_mid_flight() {
    let rig = run_cancelled_in_flight(json!({ "operation": "move" }), movie()).await;
    assert!(!rig.notifications().iter().any(|(title, _)| title == "Transfer complete"));
    assert!(!rig.activity().iter().any(|entry| entry["type"] == "upload" && entry["level"] == "info"));
}

// ---------------------------------------------------------------------------
// duplicate handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn passes_delete_local_protection_and_rename_duplicates_from_the_connection_to_the_backend() {
    let rig = run_one(json!({ "folderMode": "mirror_clean", "renameDuplicates": true }), TransferOutcome::default(), vec![movie()]).await;

    let (_job, options) = rig.factory.calls().remove(0);
    assert!(options.protect_preexisting);
    assert!(options.rename_duplicates);
}

#[tokio::test]
async fn does_not_protect_pre_existing_remote_files_for_plain_copy_connections() {
    let rig = run_one(json!({ "operation": "copy", "folderMode": "mirror" }), TransferOutcome::default(), vec![movie()]).await;

    let (_job, options) = rig.factory.calls().remove(0);
    assert!(!options.protect_preexisting);
    assert!(!options.rename_duplicates);
}

#[tokio::test]
async fn persists_the_backend_resolved_target_through_on_upload_start() {
    let rig = rig_with(json!({ "folderMode": "mirror_clean", "renameDuplicates": true }), vec![movie()]);
    rig.factory.script_next(|call| async move {
        (call.options.on_upload_start)("movie (1).mkv");
        Ok(TransferOutcome { renamed_to: Some("movie (1).mkv".into()), ..TransferOutcome::default() })
    });
    rig.engine.start();
    rig.advance(1_000).await;

    assert!(rig.queue.writes().iter().any(|(id, update)| id == "job-1" && update.target_rel_path.as_deref() == Some("movie (1).mkv")));
}

#[tokio::test]
async fn marks_a_conflict_as_error_keeps_the_local_file_and_surfaces_the_failure() {
    let rig = run_one(json!({ "folderMode": "mirror_clean" }), TransferOutcome { conflict: true, ..TransferOutcome::default() }, vec![movie()]).await;

    assert!(rig.trash.asked().is_empty());
    let stored = rig.queue.job("job-1");
    assert_eq!(stored.status, JobStatus::Error);
    assert!(stored.error_msg.to_lowercase().contains("already exists"), "{}", stored.error_msg);
    assert!(!rig.queue.statuses_written().contains(&JobStatus::Done));
    assert!(rig.notifications().iter().any(|(title, body)| title == "Transfer failed" && body.contains("movie.mkv")));
    assert!(rig.activity().iter().any(|entry| entry["level"] == "error" && entry["type"] == "upload"));
}

#[tokio::test]
async fn completes_a_renamed_upload_job_done_local_source_deleted_renamed_name_reported() {
    let rig = run_one(
        json!({ "folderMode": "mirror_clean", "renameDuplicates": true }),
        TransferOutcome { renamed_to: Some("movie (1).mkv".into()), ..TransferOutcome::default() },
        vec![movie()],
    )
    .await;

    assert_eq!(rig.queue.job("job-1").status, JobStatus::Done);
    assert_eq!(rig.trash.asked(), vec!["C:\\watch\\movie.mkv"]);
    assert!(rig.notifications().iter().any(|(title, body)| title == "Transfer complete" && body.contains("movie (1).mkv")));
}

// ---------------------------------------------------------------------------
// the local delete is routed through the Recycle Bin, and its outcome logged
// ---------------------------------------------------------------------------

fn logged(rig: &ScriptedEngine, level: LogLevel, needle: &str) -> bool {
    rig.log_lines().iter().any(|(logged_level, line)| *logged_level == level && line.contains(needle))
}

#[tokio::test]
async fn calls_the_bin_and_logs_a_recycle() {
    let rig = run_one(json!({ "operation": "move" }), TransferOutcome::default(), vec![movie()]).await;

    assert_eq!(rig.trash.asked(), vec!["C:\\watch\\movie.mkv"]);
    assert!(logged(&rig, LogLevel::Info, "Recycled"), "{:?}", rig.log_lines());
}

#[tokio::test]
async fn logs_the_outright_delete_with_the_bin_refusal_reason() {
    let dir = TempDir::new().unwrap();
    let source: PathBuf = dir.path().join("movie.mkv");
    std::fs::write(&source, "data").unwrap();
    let mut queued = job_fixture("job-1", &source.to_string_lossy(), "movie.mkv", "conn-1");
    queued.filename = "movie.mkv".into();
    let rig = ScriptedEngine::with_trash(vec![queued], vec![nas(json!({ "operation": "move" }))], ScriptedTrash::refusing("not supported on this volume"));
    rig.engine.start();
    rig.advance(1_000).await;

    assert!(!source.exists(), "a move connection leaves nothing behind even when the bin refuses");
    assert!(logged(&rig, LogLevel::Warn, "not supported on this volume"), "{:?}", rig.log_lines());
    assert!(!logged(&rig, LogLevel::Info, "Recycled"));
}

#[tokio::test]
async fn logs_a_failure_when_the_delete_could_not_happen_at_all() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("locked");
    std::fs::create_dir_all(source.join("inner")).unwrap();
    let mut queued = job_fixture("job-1", &source.to_string_lossy(), "movie.mkv", "conn-1");
    queued.filename = "movie.mkv".into();
    let rig = ScriptedEngine::with_trash(vec![queued], vec![nas(json!({ "operation": "move" }))], ScriptedTrash::refusing("no bin"));
    rig.engine.start();
    rig.advance(1_000).await;

    assert!(source.exists());
    assert!(logged(&rig, LogLevel::Warn, "Could not delete local source after transfer"), "{:?}", rig.log_lines());
}

// ---------------------------------------------------------------------------
// transfers interrupted by the network
// ---------------------------------------------------------------------------

async fn requeues_after(error: TransferError) {
    let rig = rig_with(json!({}), vec![job("job-1", "a.mkv")]);
    rig.factory.fail_next(error);
    rig.engine.start();
    rig.advance(1_000).await;

    assert_eq!(rig.queue.statuses_written(), vec![JobStatus::Transferring, JobStatus::Pending]);
    assert!(!rig.notifications().iter().any(|(title, _)| title == "Transfer failed"));
}

#[tokio::test]
async fn re_queues_the_job_after_a_reset_connection_instead_of_failing_it() {
    requeues_after(os_error("ECONNRESET")).await;
}

#[tokio::test]
async fn re_queues_the_job_after_an_unreachable_host_instead_of_failing_it() {
    requeues_after(os_error("EHOSTUNREACH")).await;
}

#[tokio::test]
async fn re_queues_the_job_after_a_dead_ssh_session_instead_of_failing_it() {
    requeues_after(TransferError::message("Keepalive timeout")).await;
}

#[tokio::test]
async fn re_queues_the_job_after_an_aborted_transfer_instead_of_failing_it() {
    requeues_after(TransferError::aborted()).await;
}

#[tokio::test]
async fn still_fails_the_job_for_an_error_the_network_did_not_cause() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.mkv")]);
    rig.factory.fail_next(TransferError::message("Permission denied"));
    rig.engine.start();
    rig.advance(1_000).await;

    assert_eq!(rig.queue.statuses_written(), vec![JobStatus::Transferring, JobStatus::Error]);
}

#[tokio::test]
async fn waits_before_trying_again_so_a_nas_that_is_down_is_not_hammered() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.mkv")]);
    rig.factory.fail_next(os_error("ECONNREFUSED"));
    rig.factory.fail_next(os_error("ECONNREFUSED"));
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(rig.factory.call_count(), 1);

    rig.advance(3_000).await;
    assert_eq!(rig.factory.call_count(), 1);

    rig.advance(5_000).await;
    assert_eq!(rig.factory.call_count(), 2);
}

#[tokio::test]
async fn interrupt_transfer_aborts_the_transfer_in_flight_and_retries_it_at_once() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.mkv")]);
    let aborted_seen: Arc<Mutex<Option<winraid_lib::transfer::backend::AbortSignal>>> = Arc::default();
    let capture = aborted_seen.clone();
    rig.factory.script_next(move |call| async move {
        let signal = call.options.signal.clone();
        *capture.lock().unwrap() = Some(signal.clone());
        signal.aborted().await;
        Err(TransferError::aborted())
    });
    rig.engine.start();
    rig.advance(1_000).await;
    assert!(!aborted_seen.lock().unwrap().as_ref().unwrap().is_aborted());

    rig.engine.interrupt("system resumed from sleep");
    rig.advance(1_000).await;

    assert!(aborted_seen.lock().unwrap().as_ref().unwrap().is_aborted());
    assert_eq!(rig.factory.call_count(), 2);
    assert_eq!(rig.queue.statuses_written(), vec![JobStatus::Transferring, JobStatus::Pending, JobStatus::Transferring, JobStatus::Done]);
}

// ---------------------------------------------------------------------------
// batch notifications (one per batch, exact wording)
// ---------------------------------------------------------------------------

async fn run_batch(outcomes: &[&str]) -> ScriptedEngine {
    let jobs: Vec<Job> = (0..outcomes.len()).map(|index| job(&format!("job-{index}"), &format!("f{index}.mkv"))).collect();
    let rig = rig_with(json!({ "sftp": { "remotePath": "/media" } }), jobs);
    for outcome in outcomes {
        if *outcome == "fail" {
            rig.factory.fail_next(TransferError::os("3", "Permission denied"));
        } else {
            rig.factory.outcome_next(TransferOutcome::default());
        }
    }
    rig.engine.start();
    for _ in 0..20 {
        rig.advance(800).await;
        if rig.queue.statuses().iter().all(|(_, status)| *status == JobStatus::Done || *status == JobStatus::Error) {
            break;
        }
    }
    rig.advance(800).await;
    rig.engine.stop();
    rig
}

#[tokio::test]
async fn batch_notifications_name_the_file_when_the_batch_is_a_single_file() {
    let rig = run_batch(&["ok"]).await;
    assert_eq!(rig.notifications(), vec![("Transfer complete".to_string(), "f0.mkv".to_string())]);
}

#[tokio::test]
async fn batch_notifications_raise_one_notification_for_a_batch_of_many_files() {
    let rig = run_batch(&["ok"; 12]).await;
    assert_eq!(rig.notifications(), vec![("Transfer complete".to_string(), "12 files transferred".to_string())]);
}

#[tokio::test]
async fn batch_notifications_report_failures_beside_the_completions_once_each() {
    let rig = run_batch(&["ok", "fail", "ok", "fail", "fail"]).await;
    assert_eq!(
        rig.notifications(),
        vec![
            ("Transfer complete".to_string(), "2 files transferred".to_string()),
            ("Transfer failed".to_string(), "3 files failed".to_string()),
        ]
    );
}

#[tokio::test]
async fn batch_notifications_keep_the_file_and_reason_when_a_single_file_failed() {
    let rig = run_batch(&["fail"]).await;
    assert_eq!(rig.notifications(), vec![("Transfer failed".to_string(), "f0.mkv: Permission denied".to_string())]);
}

// ---------------------------------------------------------------------------
// engine events and cancel replies (the payload shapes the renderer feed forwards)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sends_started_progress_and_done_events_with_the_jobs_state() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.txt")]);
    rig.factory.script_next(|call| async move {
        call.progress.emit(50, 100);
        real_sleep(30).await;
        call.progress.emit(100, 100);
        Ok(TransferOutcome::default())
    });
    rig.engine.start();
    rig.advance(1_000).await;

    let events = rig.events();
    let started = events.iter().find_map(|event| if let EngineEvent::Started { job } = event { Some(job.clone()) } else { None }).unwrap();
    assert_eq!((started.status, started.progress), (JobStatus::Transferring, 0.0));
    let ticks: Vec<ProgressTick> = events.iter().filter_map(|event| if let EngineEvent::Progress(tick) = event { Some(tick.clone()) } else { None }).collect();
    assert_eq!(ticks.first().unwrap(), &ProgressTick { job_id: "job-1".into(), percent: 50, bytes_transferred: 50, total_bytes: 100 });
    let done = events.iter().find_map(|event| if let EngineEvent::Done { job, landed_name } = event { Some((job.clone(), landed_name.clone())) } else { None }).unwrap();
    assert_eq!((done.0.status, done.0.progress, done.1.as_str()), (JobStatus::Done, 1.0, "a.txt"));
}

#[tokio::test]
async fn sends_a_requeued_job_back_as_pending_after_a_network_failure() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.txt")]);
    rig.factory.fail_next(os_error("ECONNRESET"));
    rig.engine.start();
    rig.advance(1_000).await;

    let requeued = rig.events().into_iter().find_map(|event| if let EngineEvent::Requeued { job } = event { Some(job) } else { None }).unwrap();
    assert_eq!((requeued.status, requeued.progress), (JobStatus::Pending, 0.0));
}

#[tokio::test]
async fn cancelling_a_pending_job_removes_it_from_the_queue_and_tells_the_renderer() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.txt")]);

    assert_eq!(rig.engine.cancel("job-1"), CancelReply { ok: true, error: None });

    let writes = rig.queue.writes();
    assert_eq!(writes[0].0, "job-1");
    assert_eq!((writes[0].1.status, writes[0].1.error_msg.as_deref()), (Some(JobStatus::Error), Some("Cancelled")));
    assert_eq!(rig.queue.removed(), vec!["job-1"]);
    assert!(rig.events().contains(&EngineEvent::CancelledRemoved { job_id: "job-1".into() }));
}

#[tokio::test]
async fn cancelling_a_running_job_marks_it_error_cancelled_and_tells_the_renderer() {
    let mut running = job("job-1", "a.txt");
    running.status = JobStatus::Transferring;
    let rig = rig_with(json!({}), vec![running]);

    assert_eq!(rig.engine.cancel("job-1"), CancelReply { ok: true, error: None });

    assert!(rig.queue.removed().is_empty());
    let event = rig.events().into_iter().find_map(|event| if let EngineEvent::CancelledRunning { job_id, job } = event { Some((job_id, job)) } else { None }).unwrap();
    assert_eq!(event.0, "job-1");
    assert_eq!((event.1.status, event.1.error_msg.as_str()), (JobStatus::Error, "Cancelled"));
}

#[tokio::test]
async fn reports_an_unknown_job_without_touching_the_queue() {
    let rig = rig_with(json!({}), vec![]);

    assert_eq!(rig.engine.cancel("nope"), CancelReply { ok: false, error: Some("job not found".into()) });
    assert!(rig.queue.writes().is_empty());
    assert!(rig.events().is_empty());
}

#[tokio::test]
async fn runs_as_many_transfers_at_once_as_the_transfer_concurrency_setting_says_read_live() {
    let jobs: Vec<Job> = ["a", "b", "c"].iter().map(|name| job(&format!("job-{name}"), &format!("{name}.txt"))).collect();
    let rig = rig_with(json!({}), jobs);
    for _ in 0..3 {
        rig.factory.hang_next();
    }
    *rig.concurrency.lock().unwrap() = Some(2.0);
    rig.engine.start();
    rig.advance(1_000).await;
    assert_eq!(started_ids(&rig), vec!["job-a", "job-b"]);

    *rig.concurrency.lock().unwrap() = Some(3.0);
    rig.advance(1_000).await;
    assert_eq!(started_ids(&rig), vec!["job-a", "job-b", "job-c"]);
}

#[tokio::test]
async fn stops_delivering_to_a_listener_that_unsubscribed() {
    let rig = rig_with(json!({}), vec![job("job-1", "a.txt")]);
    let seen: Arc<Mutex<usize>> = Arc::default();
    let counter = seen.clone();
    let unsubscribe = rig.engine.subscribe(Arc::new(move |_event: &EngineEvent| *counter.lock().unwrap() += 1));
    unsubscribe();
    rig.engine.start();
    rig.advance(1_000).await;

    assert_eq!(*seen.lock().unwrap(), 0);
}

// ---------------------------------------------------------------------------
// rules the JS engine states only in its code
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fails_a_job_with_an_unknown_connection_with_the_documented_message() {
    let rig = ScriptedEngine::new(vec![job_fixture("job-1", "C:\\watch\\a.mkv", "a.mkv", "gone")], vec![]);
    rig.engine.start();
    rig.advance(1_000).await;

    let stored = rig.queue.job("job-1");
    assert_eq!((stored.status, stored.error_msg.as_str()), (JobStatus::Error, "Connection not found or deleted."));
    assert_eq!(rig.factory.call_count(), 0);
}

#[tokio::test]
async fn logs_the_transfer_with_the_first_eight_characters_of_its_connection_id() {
    let mut queued = job("job-1", "a.mkv");
    queued.connection_id = Some("0123456789abcdef".into());
    let rig = ScriptedEngine::new(vec![queued], vec![sftp_connection("0123456789abcdef", json!({}))]);
    rig.engine.start();
    rig.advance(1_000).await;

    assert!(logged(&rig, LogLevel::Info, "Transferring: a.mkv [01234567]"), "{:?}", rig.log_lines());
}
