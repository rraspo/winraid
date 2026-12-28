//! The small pure pieces of the transfer engine: the renderer feed, the
//! concurrency setting, duplicate names, error classification, the batch
//! notifications, the local delete and the activity helpers. Twins of
//! `renderer-feed.test.js`, `concurrency.test.js`, `duplicate-names.test.js`,
//! `local-delete.test.js` and the notification wording of
//! `engine.notifications.test.js`.
//!
//! The feed runs on the manual clock: the host calls `flush_due()` every few
//! tens of milliseconds, and a change that waited a whole interval is sent.

mod transfer_common;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;
use transfer_common::scripted::{job_fixture, ScriptedTrash};
use transfer_common::*;
use winraid_lib::transfer::activity::{remote_targets, upload_dest_dir, upload_failure_entry, upload_success_entry};
use winraid_lib::transfer::concurrency::{concurrency_setting, transfer_concurrency, DEFAULT_TRANSFER_CONCURRENCY, MAX_TRANSFER_CONCURRENCY};
use winraid_lib::transfer::duplicate_names::{duplicate_name, find_available_rel_path, MAX_DUPLICATE_ATTEMPTS};
use winraid_lib::transfer::engine::EngineEvent;
use winraid_lib::transfer::errors::{friendly_error, is_network_error, TransferError, NETWORK_CODES, NETWORK_MESSAGES};
use winraid_lib::transfer::feed::{forward_to_feed, ProgressTick, RendererFeed, FEED_INTERVAL_MS, QUEUE_UPDATED, TRANSFER_PROGRESS};
use winraid_lib::transfer::local_delete::{delete_local_file, LocalDelete};
use winraid_lib::transfer::notifications::BatchOutcome;
use winraid_lib::transfer::queue_data::{Job, JobStatus};

// ---------------------------------------------------------------------------
// the renderer feed
// ---------------------------------------------------------------------------

type Sent = Arc<Mutex<Vec<(String, Value)>>>;

fn feed_rig() -> (RendererFeed, Sent, Arc<ManualClock>) {
    let sent: Sent = Arc::default();
    let clock = ManualClock::new();
    let sink = sent.clone();
    let feed = RendererFeed::new(Arc::new(move |channel, payload| sink.lock().unwrap().push((channel.to_string(), payload))), clock.clone(), FEED_INTERVAL_MS);
    (feed, sent, clock)
}

fn feed_job(id: &str, status: JobStatus) -> Job {
    let mut job = job_fixture(id, &format!("/media/{id}.mkv"), &format!("{id}.mkv"), "conn-1");
    job.status = status;
    job
}

fn updated(job: &Job) -> Value {
    json!({ "type": "updated", "job": serde_json::to_value(job).unwrap() })
}

fn tick(job_id: &str, percent: u32) -> ProgressTick {
    ProgressTick { job_id: job_id.to_string(), percent, bytes_transferred: percent as u64, total_bytes: 100 }
}

fn tick_value(job_id: &str, percent: u32) -> Value {
    json!({ "jobId": job_id, "percent": percent, "bytesTransferred": percent, "totalBytes": 100 })
}

fn passed(feed: &RendererFeed, clock: &ManualClock, milliseconds: i64) {
    clock.advance(milliseconds);
    feed.flush_due();
}

fn sent_of(sent: &Sent) -> Vec<(String, Value)> {
    sent.lock().unwrap().clone()
}

#[test]
fn the_feed_interval_is_250_ms() {
    assert_eq!(FEED_INTERVAL_MS, 250);
    assert_eq!((QUEUE_UPDATED, TRANSFER_PROGRESS), ("queue:updated", "transfer:progress"));
}

#[test]
fn sends_the_first_change_after_a_quiet_spell_at_once() {
    let (feed, sent, _clock) = feed_rig();
    let job = feed_job("a", JobStatus::Transferring);
    feed.job(job.clone());

    assert_eq!(sent_of(&sent), vec![("queue:updated".to_string(), updated(&job))]);
}

#[test]
fn sends_at_most_once_per_interval_while_busy_and_only_each_jobs_latest_state() {
    let (feed, sent, clock) = feed_rig();
    feed.job(feed_job("a", JobStatus::Transferring));
    sent.lock().unwrap().clear();

    for index in 0..50 {
        feed.job(feed_job(&format!("f{index}"), JobStatus::Transferring));
        feed.job(feed_job(&format!("f{index}"), JobStatus::Done));
    }
    feed.job(feed_job("a", JobStatus::Done));
    passed(&feed, &clock, FEED_INTERVAL_MS - 1);
    assert!(sent_of(&sent).is_empty());

    passed(&feed, &clock, 1);
    let messages = sent_of(&sent);
    assert_eq!(messages.len(), 51);
    assert!(messages.iter().all(|(channel, payload)| channel == "queue:updated" && payload["job"]["status"] == "DONE"));
    assert!(messages.iter().any(|(_, payload)| payload["job"]["id"] == "a"));
}

#[test]
fn always_sends_what_is_still_waiting_once_the_burst_ends() {
    let (feed, sent, clock) = feed_rig();
    feed.job(feed_job("a", JobStatus::Transferring));
    feed.job(feed_job("a", JobStatus::Done));

    passed(&feed, &clock, FEED_INTERVAL_MS);

    let statuses: Vec<Value> = sent_of(&sent).into_iter().map(|(_, payload)| payload["job"]["status"].clone()).collect();
    assert_eq!(statuses, vec![json!("TRANSFERRING"), json!("DONE")]);
}

#[test]
fn sends_each_jobs_latest_progress_after_its_state_and_drops_ticks_for_jobs_that_settled() {
    let (feed, sent, clock) = feed_rig();
    feed.job(feed_job("quiet", JobStatus::Pending));
    sent.lock().unwrap().clear();
    let running = feed_job("a", JobStatus::Transferring);
    let finished = feed_job("c", JobStatus::Done);
    feed.job(running.clone());
    feed.progress(tick("a", 10));
    feed.progress(tick("a", 60));
    feed.progress(tick("b", 30));
    feed.progress(tick("c", 90));
    feed.job(finished.clone());

    passed(&feed, &clock, FEED_INTERVAL_MS);

    assert_eq!(
        sent_of(&sent),
        vec![
            ("queue:updated".to_string(), updated(&running)),
            ("queue:updated".to_string(), updated(&finished)),
            ("transfer:progress".to_string(), tick_value("a", 60)),
            ("transfer:progress".to_string(), tick_value("b", 30)),
        ]
    );
}

#[test]
fn sends_a_user_action_at_once_after_the_states_waiting_before_it() {
    let (feed, sent, clock) = feed_rig();
    feed.job(feed_job("quiet", JobStatus::Pending));
    sent.lock().unwrap().clear();
    let running = feed_job("a", JobStatus::Transferring);
    feed.job(running.clone());

    feed.now("queue:updated", json!({ "type": "removed", "jobId": "b" }));

    assert_eq!(
        sent_of(&sent),
        vec![("queue:updated".to_string(), updated(&running)), ("queue:updated".to_string(), json!({ "type": "removed", "jobId": "b" }))]
    );
    passed(&feed, &clock, 1_000);
    assert_eq!(sent_of(&sent).len(), 2);
}

#[test]
fn serialises_a_job_with_the_camel_case_keys_the_renderer_reads() {
    let (feed, sent, _clock) = feed_rig();
    let mut job = feed_job("a", JobStatus::Transferring);
    job.size = Some(10);
    job.target_rel_path = Some("a (1).mkv".into());
    feed.job(job);

    let payload = sent_of(&sent).remove(0).1;
    let keys: Vec<&str> = payload["job"].as_object().unwrap().keys().map(String::as_str).collect();
    assert!(keys.contains(&"srcPath") && keys.contains(&"relPath") && keys.contains(&"errorMsg") && keys.contains(&"connectionId") && keys.contains(&"createdAt"));
    assert_eq!(payload["job"]["status"], "TRANSFERRING");
    assert_eq!(payload["job"]["targetRelPath"], "a (1).mkv");
}

// ---------------------------------------------------------------------------
// forwarding engine events to the feed
// ---------------------------------------------------------------------------

type Forward = Arc<dyn Fn(&EngineEvent) + Send + Sync>;

fn forwarding_rig() -> (Forward, Sent, Arc<ManualClock>, Arc<RendererFeed>) {
    let (feed, sent, clock) = feed_rig();
    let feed = Arc::new(feed);
    (forward_to_feed(feed.clone()), sent, clock, feed)
}

#[test]
fn forwards_a_started_job_as_an_updated_message() {
    let (forward, sent, _clock, _feed) = forwarding_rig();
    let job = feed_job("a", JobStatus::Transferring);
    forward(&EngineEvent::Started { job: job.clone() });
    assert_eq!(sent_of(&sent), vec![("queue:updated".to_string(), updated(&job))]);
}

#[test]
fn forwards_progress_as_a_transfer_progress_message_after_the_interval() {
    let (forward, sent, clock, feed) = forwarding_rig();
    forward(&EngineEvent::Started { job: feed_job("quiet", JobStatus::Transferring) });
    sent.lock().unwrap().clear();
    forward(&EngineEvent::Progress(tick("quiet", 50)));
    passed(&feed, &clock, FEED_INTERVAL_MS);

    assert_eq!(sent_of(&sent), vec![("transfer:progress".to_string(), tick_value("quiet", 50))]);
}

#[test]
fn forwards_done_skipped_conflict_failed_and_requeued_as_updated_messages() {
    let (forward, sent, clock, feed) = forwarding_rig();
    let jobs: Vec<Job> = ["d", "s", "c", "f", "r"].iter().map(|id| feed_job(id, JobStatus::Done)).collect();
    forward(&EngineEvent::Started { job: feed_job("first", JobStatus::Transferring) });
    sent.lock().unwrap().clear();
    forward(&EngineEvent::Done { job: jobs[0].clone(), landed_name: "d.mkv".into() });
    forward(&EngineEvent::Skipped { job: jobs[1].clone() });
    forward(&EngineEvent::Conflict { job: jobs[2].clone(), message: "x".into() });
    forward(&EngineEvent::Failed { job: jobs[3].clone(), message: "y".into() });
    forward(&EngineEvent::Requeued { job: jobs[4].clone() });
    passed(&feed, &clock, FEED_INTERVAL_MS);

    let ids: Vec<Value> = sent_of(&sent).into_iter().map(|(_, payload)| payload["job"]["id"].clone()).collect();
    assert_eq!(ids, vec![json!("d"), json!("s"), json!("c"), json!("f"), json!("r")]);
}

#[test]
fn forwards_a_cancelled_pending_job_as_a_removed_message_at_once() {
    let (forward, sent, _clock, _feed) = forwarding_rig();
    forward(&EngineEvent::CancelledRemoved { job_id: "job-1".into() });
    assert_eq!(sent_of(&sent), vec![("queue:updated".to_string(), json!({ "type": "removed", "jobId": "job-1" }))]);
}

#[test]
fn forwards_a_cancelled_running_job_as_an_updated_message_at_once() {
    let (forward, sent, _clock, _feed) = forwarding_rig();
    let mut job = feed_job("job-1", JobStatus::Error);
    job.error_msg = "Cancelled".into();
    forward(&EngineEvent::CancelledRunning { job_id: "job-1".into(), job: job.clone() });
    assert_eq!(sent_of(&sent), vec![("queue:updated".to_string(), updated(&job))]);
}

#[test]
fn forwards_the_state_of_a_job_cancelled_while_its_transfer_ended_at_once() {
    let (forward, sent, _clock, _feed) = forwarding_rig();
    let mut job = feed_job("job-1", JobStatus::Error);
    job.error_msg = "Cancelled".into();
    forward(&EngineEvent::CancelledAfterTransfer { job_id: "job-1".into(), job: job.clone() });
    assert_eq!(sent_of(&sent), vec![("queue:updated".to_string(), updated(&job))]);
}

// ---------------------------------------------------------------------------
// the concurrency setting
// ---------------------------------------------------------------------------

#[test]
fn defaults_to_4_and_caps_at_8() {
    assert_eq!(DEFAULT_TRANSFER_CONCURRENCY, 4);
    assert_eq!(MAX_TRANSFER_CONCURRENCY, 8);
}

macro_rules! clamps {
    ($($name:ident: $setting:expr => $expected:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                assert_eq!(transfer_concurrency(Some($setting)), $expected);
            }
        )*
    };
}

clamps! {
    clamps_1_to_1: 1.0 => 1,
    clamps_4_to_4: 4.0 => 4,
    clamps_8_to_8: 8.0 => 8,
    clamps_9_to_8: 9.0 => 8,
    clamps_infinity_to_8: f64::INFINITY => 8,
    clamps_0_to_1: 0.0 => 1,
    clamps_minus_2_to_1: -2.0 => 1,
    clamps_minus_infinity_to_1: f64::NEG_INFINITY => 1,
    clamps_2_9_to_2: 2.9 => 2,
}

#[test]
fn treats_a_missing_or_nan_setting_as_the_default() {
    assert_eq!(transfer_concurrency(None), 4);
    assert_eq!(transfer_concurrency(Some(f64::NAN)), 4);
}

#[test]
fn reads_only_a_json_number_as_the_setting() {
    assert_eq!(concurrency_setting(&json!(3)), Some(3.0));
    assert_eq!(concurrency_setting(&json!(2.5)), Some(2.5));
    for not_a_number in [json!("3"), json!("many"), Value::Null, json!({}), json!([2]), json!(true)] {
        assert_eq!(concurrency_setting(&not_a_number), None, "{not_a_number}");
    }
}

// ---------------------------------------------------------------------------
// duplicate names
// ---------------------------------------------------------------------------

#[test]
fn inserts_the_counter_before_the_extension() {
    assert_eq!(duplicate_name("movie.mkv", 1), "movie (1).mkv");
    assert_eq!(duplicate_name("movie.mkv", 12), "movie (12).mkv");
}

#[test]
fn appends_the_counter_when_the_file_has_no_extension() {
    assert_eq!(duplicate_name("README", 1), "README (1)");
}

#[test]
fn treats_a_leading_dot_as_part_of_the_name_not_an_extension() {
    assert_eq!(duplicate_name(".env", 1), ".env (1)");
}

#[test]
fn only_splits_on_the_last_dot_for_multi_dot_names() {
    assert_eq!(duplicate_name("backup.tar.gz", 2), "backup.tar (2).gz");
}

#[test]
fn renames_only_the_basename_of_a_nested_rel_path() {
    assert_eq!(duplicate_name("shows/s01/ep1.mkv", 3), "shows/s01/ep1 (3).mkv");
}

#[tokio::test]
async fn returns_name_1_ext_when_only_the_original_is_taken() {
    let taken: HashSet<String> = ["movie.mkv".to_string()].into();
    let result = find_available_rel_path("movie.mkv", move |candidate| {
        let taken = taken.clone();
        async move { taken.contains(&candidate) }
    })
    .await;
    assert_eq!(result.unwrap(), "movie (1).mkv");
}

#[tokio::test]
async fn skips_past_every_taken_counter_to_the_first_free_one() {
    let taken: HashSet<String> = ["movie.mkv", "movie (1).mkv", "movie (2).mkv"].iter().map(|name| name.to_string()).collect();
    let result = find_available_rel_path("movie.mkv", move |candidate| {
        let taken = taken.clone();
        async move { taken.contains(&candidate) }
    })
    .await;
    assert_eq!(result.unwrap(), "movie (3).mkv");
}

#[tokio::test]
async fn preserves_the_directory_part_while_probing() {
    let probed: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = probed.clone();
    let result = find_available_rel_path("shows/s01/ep1.mkv", move |candidate| {
        record.lock().unwrap().push(candidate);
        async { false }
    })
    .await;
    assert_eq!(result.unwrap(), "shows/s01/ep1 (1).mkv");
    assert_eq!(*probed.lock().unwrap(), vec!["shows/s01/ep1 (1).mkv"]);
}

#[tokio::test]
async fn gives_up_with_an_error_instead_of_probing_forever() {
    let probes: Arc<Mutex<u32>> = Arc::default();
    let counter = probes.clone();
    let error = find_available_rel_path("movie.mkv", move |_candidate| {
        *counter.lock().unwrap() += 1;
        async { true }
    })
    .await
    .unwrap_err();
    assert!(error.message.to_lowercase().contains("duplicate"));
    assert_eq!(error.message, "No free duplicate name for \"movie.mkv\" after 1000 attempts");
    assert_eq!(*probes.lock().unwrap(), MAX_DUPLICATE_ATTEMPTS);
}

// ---------------------------------------------------------------------------
// error classification
// ---------------------------------------------------------------------------

#[test]
fn recognises_every_network_code_and_message() {
    for code in NETWORK_CODES {
        assert!(is_network_error(&TransferError::os(code, "x")), "{code}");
    }
    for message in NETWORK_MESSAGES {
        assert!(is_network_error(&TransferError::message(format!("prefix {message} suffix"))), "{message}");
    }
    assert_eq!(NETWORK_CODES.len(), 12);
    assert_eq!(NETWORK_MESSAGES.len(), 6);
}

#[test]
fn does_not_take_an_ordinary_failure_for_a_network_one() {
    for error in [TransferError::message("Permission denied"), os_error_with("EACCES", "no"), TransferError::sftp(4, "Failure"), TransferError::message("connection lost")] {
        assert!(!is_network_error(&error), "{error}");
    }
}

#[test]
fn builds_the_aborted_and_lost_errors_as_network_errors() {
    assert!(is_network_error(&TransferError::aborted()));
    assert_eq!(TransferError::aborted().message, "Transfer interrupted");
    assert!(is_network_error(&TransferError::connection_lost(None)));
    assert_eq!(TransferError::connection_lost(Some("read ECONNRESET")).message, "Connection lost: read ECONNRESET");
}

// CURRENT BEHAVIOUR, questionable: the refused-connection mapping can never be
// reached from a real job, because a refused connection is a network error and
// is requeued; the mapping itself is still pinned.
#[test]
fn maps_each_error_to_its_short_message() {
    let cases: Vec<(TransferError, &str)> = vec![
        (os_error_with("ENOENT", "x"), "Source file not found"),
        (TransferError::message("ENOENT: no such file or directory"), "Source file not found"),
        (TransferError::message("No such file"), "Remote path not found"),
        (os_error_with("ECONNREFUSED", "x"), "Connection refused"),
        (TransferError::message("connect ECONNREFUSED 10.0.0.1:22"), "Connection refused"),
        (os_error_with("ETIMEDOUT", "x"), "Connection timed out"),
        (TransferError::message("Operation timed out"), "Connection timed out"),
        (TransferError::message("Authentication failed for user"), "Authentication failed"),
        (TransferError::message("All configured authentication methods failed"), "Authentication failed"),
        (TransferError::message("Permission denied (publickey)"), "Permission denied"),
        (TransferError::message("Something odd"), "Something odd"),
    ];
    for (error, expected) in cases {
        assert_eq!(friendly_error(&error), expected, "{error}");
    }
}

#[test]
fn cuts_a_message_longer_than_60_characters_to_57_plus_an_ellipsis_and_keeps_one_of_exactly_60() {
    assert_eq!(friendly_error(&TransferError::message("y".repeat(60))), "y".repeat(60));
    assert_eq!(friendly_error(&TransferError::message("y".repeat(61))), format!("{}\u{2026}", "y".repeat(57)));
}

// ---------------------------------------------------------------------------
// batch notifications
// ---------------------------------------------------------------------------

fn pair(title: &str, body: &str) -> (String, String) {
    (title.to_string(), body.to_string())
}

#[test]
fn a_batch_of_one_completion_names_the_landed_file() {
    let mut batch = BatchOutcome::default();
    batch.completed("f0.mkv");
    assert!(!batch.is_empty());
    assert_eq!(batch.take_notifications(), vec![pair("Transfer complete", "f0.mkv")]);
}

#[test]
fn a_batch_of_many_completions_is_one_count() {
    let mut batch = BatchOutcome::default();
    for index in 0..12 {
        batch.completed(&format!("f{index}.mkv"));
    }
    assert_eq!(batch.take_notifications(), vec![pair("Transfer complete", "12 files transferred")]);
}

#[test]
fn a_batch_reports_failures_beside_the_completions_once_each() {
    let mut batch = BatchOutcome::default();
    batch.completed("a.mkv");
    batch.completed("c.mkv");
    for index in 0..3 {
        batch.failed(&format!("f{index}.mkv: Permission denied"));
    }
    assert_eq!(batch.take_notifications(), vec![pair("Transfer complete", "2 files transferred"), pair("Transfer failed", "3 files failed")]);
}

#[test]
fn a_single_failure_keeps_the_file_and_reason() {
    let mut batch = BatchOutcome::default();
    batch.failed("f0.mkv: Permission denied");
    assert_eq!(batch.take_notifications(), vec![pair("Transfer failed", "f0.mkv: Permission denied")]);
}

#[test]
fn an_empty_batch_gives_no_notification_and_a_taken_batch_starts_over() {
    let mut batch = BatchOutcome::default();
    assert!(batch.is_empty());
    assert!(batch.take_notifications().is_empty());
    batch.completed("a.mkv");
    batch.take_notifications();
    assert!(batch.is_empty());
    assert!(batch.take_notifications().is_empty());
}

// ---------------------------------------------------------------------------
// deleting a local file the app owns
// ---------------------------------------------------------------------------

#[test]
fn sends_it_to_the_recycle_bin() {
    let trash = ScriptedTrash::accepting();
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, "x").unwrap();

    let result = delete_local_file(trash.as_ref(), &file);

    assert_eq!(result, LocalDelete::Recycled);
    assert_eq!(trash.asked(), vec![file.to_string_lossy().into_owned()]);
}

#[test]
fn deletes_it_outright_when_there_is_no_recycle_bin_to_take_it() {
    let trash = ScriptedTrash::refusing("not supported on this volume");
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, "x").unwrap();

    let result = delete_local_file(trash.as_ref(), &file);

    assert_eq!(result, LocalDelete::Deleted { reason: "not supported on this volume".into() });
    assert!(!file.exists());
}

#[test]
fn reports_a_delete_that_could_not_happen_at_all() {
    let trash = ScriptedTrash::refusing("no bin");
    let dir = TempDir::new().unwrap();
    let locked = dir.path().join("locked");
    std::fs::create_dir_all(locked.join("inner")).unwrap();

    match delete_local_file(trash.as_ref(), &locked) {
        LocalDelete::Failed { error } => assert!(!error.is_empty()),
        other => panic!("expected a failure, got {other:?}"),
    }
    assert!(locked.exists());
}

#[test]
fn treats_an_already_gone_file_as_done() {
    let trash = ScriptedTrash::refusing("ENOENT");
    let dir = TempDir::new().unwrap();

    let result = delete_local_file(trash.as_ref(), &dir.path().join("gone.jpg"));

    assert!(matches!(result, LocalDelete::Deleted { .. } | LocalDelete::Recycled), "{result:?}");
}

// ---------------------------------------------------------------------------
// activity entries and write keys
// ---------------------------------------------------------------------------

fn sftp_conn() -> Value {
    json!({ "id": "conn-1", "type": "sftp", "name": "NAS", "sftp": { "host": "nas.local", "port": 2222, "remotePath": "/Backups" } })
}

fn smb_conn() -> Value {
    json!({ "id": "conn-2", "type": "smb", "name": "Share", "smb": { "host": "nas.local", "share": "Media", "remotePath": "/Backups" } })
}

#[test]
fn builds_a_lower_cased_key_per_remote_file_a_job_may_write() {
    let mut job = job_fixture("j", "/src/A.mkv", "Show//A.mkv", "conn-1");
    job.target_rel_path = Some("Show/A (1).mkv".into());
    let keys = remote_targets(Some(&sftp_conn()), &job);
    assert_eq!(keys, vec!["sftp:nas.local:2222\0/backups/show/a.mkv", "sftp:nas.local:2222\0/backups/show/a (1).mkv"]);
}

#[test]
fn keys_an_smb_connection_by_host_and_share_and_a_missing_one_by_id() {
    let job = job_fixture("j", "/src/a.mkv", "a.mkv", "conn-2");
    assert_eq!(remote_targets(Some(&smb_conn()), &job), vec!["smb:nas.local:media\0/backups/a.mkv"]);
    assert_eq!(remote_targets(None, &job), vec!["id:conn-2\0/a.mkv"]);
}

#[test]
fn uses_the_drop_destination_as_the_key_base_when_the_job_has_one() {
    let mut job = job_fixture("j", "/src/a.mkv", "a.mkv", "conn-1");
    job.remote_dest = Some("/media/inbox".into());
    assert_eq!(remote_targets(Some(&sftp_conn()), &job), vec!["sftp:nas.local:2222\0/media/inbox/a.mkv"]);
}

#[test]
fn names_the_folder_a_file_landed_in() {
    let mut nested = job_fixture("j", "/src/a.mkv", "sub/a.mkv", "conn-1");
    assert_eq!(upload_dest_dir(Some(&sftp_conn()), &nested), "/Backups/sub");
    nested.remote_dest = Some("/media/inbox".into());
    assert_eq!(upload_dest_dir(Some(&sftp_conn()), &nested), "/media/inbox/sub");
    let at_root = job_fixture("j", "/src/a.mkv", "a.mkv", "conn-1");
    assert_eq!(upload_dest_dir(None, &at_root), "/");
}

#[test]
fn builds_the_success_entry_the_activity_view_navigates_from() {
    let job = job_fixture("j", "/src/a.mkv", "sub/a.mkv", "conn-1");
    let entry = upload_success_entry(Some(&sftp_conn()), &job, "a (1).mkv");
    assert_eq!(
        entry,
        json!({
            "type": "upload", "level": "info", "connectionId": "conn-1", "title": "Uploaded a (1).mkv",
            "detail": "/Backups/sub", "nav": { "kind": "remote", "path": "/Backups/sub", "highlight": "a (1).mkv" },
        })
    );
}

#[test]
fn builds_the_failure_entry() {
    let job = job_fixture("j", "/src/a.mkv", "a.mkv", "conn-1");
    assert_eq!(
        upload_failure_entry(&job, "Permission denied"),
        json!({ "type": "upload", "level": "error", "connectionId": "conn-1", "title": "Upload failed", "detail": "Permission denied", "nav": null })
    );
}
