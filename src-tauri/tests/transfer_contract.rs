//! TRANSFER ENGINE CONTRACT SUITE
//!
//! Characterises what the transfer engine does at its boundary
//! (`start, stop, pause, resume, interrupt, enqueue, cancel, subscribe`), with
//! the queue file real and the remote faked. It is the Rust twin of
//! `electron/transfer/contract.test.js`: same scenarios, same names (in
//! snake_case), same rules. It describes behaviour, not structure; the
//! harness in `tests/transfer_common` is the only place that knows how the
//! engine is built.
//!
//! The SMB backend is not covered here (it needs Windows UNC paths); its rules
//! are identical and covered by `transfer_smb.rs`.
//!
//! RULES THE ENGINE KEEPS (each is asserted below)
//!
//!  Queue and scheduling
//!   R1  Jobs start oldest first; a job that fails does not block the next.
//!   R2  Nothing is dequeued before start, after stop, or while paused. Pause
//!       and stop never abort the transfers already running; they finish.
//!       Starting twice is the same as starting once.
//!   R3  A job moves PENDING -> TRANSFERRING -> DONE (progress 1) or ERROR
//!       (errorMsg set). Progress is reported while it runs; the renderer feed
//!       is throttled but the final tick (100%) is always sent.
//!   R4  A job whose connection was deleted fails "Connection not found or
//!       deleted."; an unknown connection type fails "Backend init failed: ...".
//!
//!  Where and how a file lands
//!   R5  Remote path = (job.remoteDest ?? connection remote root) + relPath.
//!   R6  Missing remote directories are created, parents first (mkdir -p);
//!       existing ones are not recreated.
//!   R7  The source's atime/mtime are copied to the remote file (whole
//!       seconds). A failure to set them is only logged; the job is still DONE.
//!   R8  The SFTP link is opened with a 10 s ready timeout and without
//!       recording host keys (the worker never writes config); keepalives are
//!       sent every 10 s and the link is dropped after 3 missed (so a dead link
//!       is noticed).
//!
//!  Same name already on the remote
//!   R9  Copy connections: a remote file of the SAME SIZE counts as already
//!       transferred -> "skipped", job DONE, nothing uploaded, no "complete"
//!       notification, no activity entry. A different size is overwritten.
//!   R10 Delete-local connections (operation "move", or folderMode
//!       "mirror_clean"): a fresh job never skips past or overwrites a remote
//!       file it did not write. With renameDuplicates it lands as "name (n).ext"
//!       (first free n) and reports that name; without, it is a "conflict":
//!       job ERROR "Already exists on remote - local file kept", a failure
//!       notification and activity entry, nothing uploaded, local file kept.
//!       A conflict is final (not retried by itself).
//!   R11 The path a job resolved to (targetRelPath) is stored before the first
//!       byte is written. A job that already has one resumes there: whatever is
//!       at that path is its own partial upload (never a conflict, never
//!       renamed again); same size -> skip, otherwise upload again from byte 0.
//!
//!  The local source
//!   R12 Delete-local connections remove the source (Recycle Bin first, an
//!       outright delete if the bin refuses) only after the upload completed.
//!       Never after a failure, a network requeue or a conflict. A skip deletes
//!       it only on a "move" connection whose job resumes its own upload
//!       (targetRelPath set): the remote copy is then the job's, finished before
//!       the app went down. mirror_clean keeps it on a skip (R13).
//!   R13 mirror_clean also removes emptied parent folders up to, never
//!       including, the watched root, unless keepEmptyDirs; only after a real
//!       transfer (not a skip). Folders that still hold anything stay.
//!   R14 A job cancelled while it was uploading is aborted within a second and
//!       is not overwritten with DONE: it stays ERROR "Cancelled", the local
//!       source is kept even on a delete-local connection, no completion
//!       notification, and a network error from the aborted upload never puts
//!       it back to PENDING. The queue moves on to the next job.
//!       Cancelling a PENDING job removes it.
//!
//!  Failure handling
//!   R15 Network errors do not fail a job; it goes back to PENDING (progress 0)
//!       and every job of that configured connection waits: 5 s, doubling per
//!       consecutive failure, up to 60 s. Other connections' jobs go on.
//!       Network = codes ABORT_ERR ECONNRESET ECONNREFUSED ECONNABORTED
//!       ETIMEDOUT EPIPE EHOSTUNREACH EHOSTDOWN ENETUNREACH ENETDOWN ENOTFOUND
//!       EAI_AGAIN, or messages "Keepalive timeout", "Timed out while waiting
//!       for handshake", "No response from server", "Not connected",
//!       "Connection lost", "Channel open failure".
//!   R16 A completed transfer (including a skip) resets that connection's
//!       backoff.
//!   R17 interrupt() (the PC woke from sleep): resets the backoff; if a
//!       transfer is running it is aborted and requeued without any wait and
//!       retried at once. Idle, it only resets the backoff.
//!   R18 Any other error fails the job (ERROR, no backoff, queue goes on, local
//!       file kept, failure notification + activity entry) with a short message:
//!       missing source "Source file not found", "No such file" -> "Remote path
//!       not found", "Permission denied", "Authentication failed", timeouts
//!       "Connection timed out"; anything else as is, cut to 60 chars with an
//!       ellipsis.
//!   R19 After a mid-transfer disconnect the partial remote file is replaced by
//!       the retry (size differs), at the same path (R11).
//!
//!  Restart
//!   R20 The queue survives the app quitting; a job that was TRANSFERRING comes
//!       back PENDING and is transferred again; DONE jobs are not repeated.
//!
//!  The SSH connection
//!   R21 Each configured connection has at most one SSH connection, opened on
//!       its first job and reused by every job after it; two configured
//!       connections never share one.
//!   R22 It is closed after 30 s with no job (measured on the engine's clock,
//!       which advance_time moves), and on stop() or quit. The next job opens a
//!       new one.
//!   R23 A connection that errors or that the server closes is never reused:
//!       the job it was carrying is requeued (R15) and the retry opens a fresh
//!       connection, even when the close reaches no pending request (an SFTP
//!       reply that never comes must not hang the queue). A connection closed
//!       while idle is replaced on the next job without failing or requeueing
//!       it.
//!   R25 The queue drains back to back: when a job ends or one is enqueued the
//!       next starts at once, with no poll gap.
//!   R26 Up to N jobs run at once (config transferConcurrency, default 4,
//!       clamped to 1..8), sharing the connection; each reports its own
//!       progress. Two jobs that land on the same remote path never run at
//!       once. Cancelling one leaves the others running.
//!   R24 An authentication failure makes one connection attempt and fails every
//!       PENDING job of that configured connection with "Authentication
//!       failed" (a wrong password must not be tried once per file: the NAS may
//!       ban the address). Other connections' jobs are unaffected; a job queued
//!       afterwards tries again.
//!
//! CURRENT BEHAVIOUR, questionable (kept as is; each is marked where tested):
//!   Q3  ECONNREFUSED is a network error: a refused connection never fails a
//!       job, it is retried forever with backoff ("Connection refused" in the
//!       error mapping is unreachable).
//!   Q5  Same-size is the only integrity check: a different file of equal size
//!       counts as already transferred on a copy connection.

mod transfer_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use transfer_common::harness::*;
use transfer_common::nas::Hold;
use transfer_common::*;
use winraid_lib::remote::ssh::{SshTarget, KEEPALIVE_INTERVAL, KEEPALIVE_MAX};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::pool::LinkOptions;

fn remote(rel: &str) -> String {
    format!("{REMOTE}/{rel}")
}

const BODY: &str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";

fn move_connection() -> Value {
    json!({ "operation": "move" })
}

fn move_rename_connection() -> Value {
    json!({ "operation": "move", "renameDuplicates": true })
}

fn mirror_clean_connection() -> Value {
    json!({ "folderMode": "mirror_clean" })
}

const CONFLICT_MESSAGE: &str = "Already exists on remote \u{2014} local file kept";

// ---------------------------------------------------------------------------
// a transfer end to end
// ---------------------------------------------------------------------------

#[tokio::test]
async fn uploads_to_remote_root_plus_rel_path_creating_missing_folders_parents_first_and_reports_its_progress() {
    // R3 R5 R6
    let h = Harness::boot().await;
    let src = h.local_file("show/season1/ep1.mkv", BODY);
    let id = h.enqueue(&src, "show/season1/ep1.mkv");
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!(job.status.as_str(), "DONE");
    assert_eq!(job.progress, 1.0);
    assert_eq!(h.nas.file(&remote("show/season1/ep1.mkv")).unwrap().size, 1000);
    assert_eq!(h.nas.mkdir_calls(), vec!["/mnt", "/mnt/user", REMOTE, &remote("show"), &remote("show/season1")]);
    let kinds: Vec<String> = h.events().into_iter().map(|record| record.kind).collect();
    assert_eq!(kinds.first().map(String::as_str), Some("started"));
    assert_eq!(kinds.last().map(String::as_str), Some("done"));
    let last_tick = h.events_of("progress").pop().unwrap().tick.unwrap();
    assert_eq!((last_tick.job_id.as_str(), last_tick.percent, last_tick.bytes_transferred, last_tick.total_bytes), (id.as_str(), 100, 1000, 1000));
    assert!(h.notification("Transfer complete", "ep1.mkv"));
    let activity = h.activity();
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0]["type"], "upload");
    assert_eq!(activity[0]["level"], "info");
    assert_eq!(activity[0]["connectionId"], "conn-1");
    assert!(h.local_exists(&src), "a copy connection never removes the source");
}

#[tokio::test]
async fn does_not_recreate_folders_that_already_exist() {
    // R6
    let h = Harness::boot().await;
    h.nas.seed_dir(REMOTE);
    h.nas.seed_dir(&remote("show"));
    h.enqueue(&h.local("show/a.mkv"), "show/a.mkv");
    h.start();
    h.drain().await;

    assert!(h.nas.mkdir_calls().is_empty());
    assert!(h.nas.has(&remote("show/a.mkv")));
}

#[tokio::test]
async fn lands_a_dropped_job_under_its_remote_dest_instead_of_the_connection_root() {
    // R5
    let h = Harness::boot().await;
    h.enqueue_with(
        &h.local("b.mkv"),
        EnqueueArgs { rel_path: Some("b.mkv".into()), remote_dest: Some("/mnt/user/other/dropped".into()), ..EnqueueArgs::default() },
    );
    h.start();
    h.drain().await;

    assert!(h.nas.has("/mnt/user/other/dropped/b.mkv"));
    assert!(!h.nas.has(&remote("b.mkv")));
}

#[tokio::test]
async fn preserves_the_source_timestamps_on_the_remote_file() {
    // R7
    let h = Harness::boot().await;
    let src = h.local_file_dated("t.mkv", BODY, 1_700_000_000);
    h.enqueue(&src, "t.mkv");
    h.start();
    h.drain().await;

    let file = h.nas.file(&remote("t.mkv")).unwrap();
    assert_eq!((file.mtime, file.atime), (1_700_000_000, 1_700_000_000));
}

#[tokio::test]
async fn still_finishes_the_job_when_the_timestamps_cannot_be_set() {
    // R7
    let h = Harness::boot().await;
    h.nas.set_setstat_error(true);
    let id = h.enqueue(&h.local("t.mkv"), "t.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.status(&id), "DONE");
    assert_eq!(h.nas.file(&remote("t.mkv")).unwrap().size, 1000);
}

#[tokio::test]
async fn throttles_progress_events_but_always_sends_the_final_100_percent() {
    // R3
    let h = Harness::boot().await;
    h.nas.script_next(|ctx| async move {
        for step in 1..=9u64 {
            ctx.step(step * 100);
        }
        ctx.write_partial(ctx.size);
        ctx.step(ctx.size);
        Ok(())
    });
    let id = h.enqueue(&h.local("p.mkv"), "p.mkv");
    h.start();
    h.drain().await;

    let progress = h.events_of("progress");
    assert!(!progress.is_empty());
    assert!(progress.len() < 10, "{} progress events", progress.len());
    assert_eq!(progress.last().unwrap().tick.as_ref().unwrap().percent, 100);
    assert_eq!(h.job(&id).progress, 1.0);
}

#[tokio::test]
async fn starts_jobs_oldest_first_and_a_failed_job_does_not_block_the_next_one() {
    // R1
    let h = Harness::boot().await;
    let first = h.enqueue(&h.local("one.mkv"), "one.mkv");
    let second = h.enqueue(&h.local("two.mkv"), "two.mkv");
    let third = h.enqueue(&h.local("three.mkv"), "three.mkv");
    std::fs::remove_file(h.watch_dir.join("two.mkv")).unwrap();
    h.start();
    h.drain().await;

    assert_eq!(h.started_ids(), vec![first.clone(), second.clone(), third.clone()]);
    assert_eq!(h.status(&first), "DONE");
    assert_eq!(h.status(&second), "ERROR");
    assert_eq!(h.status(&third), "DONE");
}

// ---------------------------------------------------------------------------
// a name that already exists on the remote
// ---------------------------------------------------------------------------

#[tokio::test]
async fn skips_a_copy_job_when_the_remote_holds_a_same_size_file() {
    // R9
    let h = Harness::boot().await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    let src = h.local_file("a.mkv", BODY);
    let id = h.enqueue(&src, "a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.events_of("skipped"), vec![event("skipped", &id)]);
    assert_eq!(h.count_of("done"), 0);
    assert_eq!(h.status(&id), "DONE");
    assert!(h.nas.put_calls().is_empty());
    assert_eq!(h.notifications_titled("Transfer complete"), 0);
    assert!(h.activity().is_empty());
    assert!(h.local_exists(&src));
}

// CURRENT BEHAVIOUR, questionable (Q5): size is the only integrity check, so
// an unrelated file of equal size is taken for the same file.
#[tokio::test]
async fn treats_any_same_size_remote_file_as_already_transferred() {
    let h = Harness::boot().await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    h.enqueue(&h.local_file("a.mkv", &"y".repeat(1000)), "a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.count_of("skipped"), 1);
    assert!(h.nas.put_calls().is_empty());
}

#[tokio::test]
async fn uploads_over_a_remote_file_of_a_different_size() {
    // R9
    let h = Harness::boot().await;
    h.nas.seed_file(&remote("a.mkv"), 400);
    let id = h.enqueue(&h.local_file("a.mkv", BODY), "a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.count_of("done"), 1);
    assert_eq!(h.nas.file(&remote("a.mkv")).unwrap().size, 1000);
    assert_eq!(h.status(&id), "DONE");
}

async fn conflict_keeps_everything(connection: Value) {
    // R10
    let h = Harness::boot_with(connection).await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    let src = h.local_file("a.mkv", BODY);
    let id = h.enqueue(&src, "a.mkv");
    h.start();
    h.drain().await;
    h.run_for(5_000).await;

    assert_eq!(h.events_of("conflict"), vec![event_with_message("conflict", &id, CONFLICT_MESSAGE)]);
    assert_eq!(h.count_of("skipped"), 0);
    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", CONFLICT_MESSAGE));
    assert!(h.nas.put_calls().is_empty());
    assert_eq!(h.nas.file(&remote("a.mkv")).unwrap().size, 1000);
    assert!(h.local_exists(&src));
    assert!(h.notification("Transfer failed", &format!("a.mkv: {CONFLICT_MESSAGE}")));
    let activity = h.activity();
    assert_eq!(activity.len(), 1);
    assert_eq!((activity[0]["type"].as_str(), activity[0]["level"].as_str()), (Some("upload"), Some("error")));
    assert_eq!(h.count_of("started"), 1, "a conflict is final, not retried");
}

#[tokio::test]
async fn reports_a_conflict_on_a_move_connection_and_keeps_everything_even_for_a_same_size_remote_file() {
    conflict_keeps_everything(move_connection()).await;
}

#[tokio::test]
async fn reports_a_conflict_on_a_mirror_clean_connection_and_keeps_everything_even_for_a_same_size_remote_file() {
    conflict_keeps_everything(mirror_clean_connection()).await;
}

#[tokio::test]
async fn lands_next_to_it_as_name_n_ext_when_rename_duplicates_is_on_and_removes_the_source() {
    // R10
    let h = Harness::boot_with(move_rename_connection()).await;
    h.nas.seed_file(&remote("show/a.mkv"), 1000);
    h.nas.seed_file(&remote("show/a (1).mkv"), 5);
    let src = h.local_file("show/a.mkv", BODY);
    let id = h.enqueue(&src, "show/a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.nas.file(&remote("show/a (2).mkv")).unwrap().size, 1000);
    assert_eq!(h.nas.file(&remote("show/a.mkv")).unwrap().size, 1000);
    assert_eq!(h.nas.file(&remote("show/a (1).mkv")).unwrap().size, 5);
    assert_eq!(h.events_of("done"), vec![done_event(&id, "a (2).mkv")]);
    assert_eq!(h.job(&id).target_rel_path.as_deref(), Some("show/a (2).mkv"));
    assert!(!h.local_exists(&src));
}

#[tokio::test]
async fn stores_the_resolved_target_before_the_first_byte_is_written() {
    // R11
    let h = Harness::boot_with(move_rename_connection()).await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let queue = h.queue.clone();
    let seen_during_upload = seen.clone();
    let watched_id = id.clone();
    h.nas.script_next(move |ctx| async move {
        use winraid_lib::transfer::queue::QueueStore;
        let target = queue.list_jobs().into_iter().find(|job| job.id == watched_id).and_then(|job| job.target_rel_path);
        seen_during_upload.lock().unwrap().push(target);
        ctx.complete();
        Ok(())
    });
    h.start();
    h.drain().await;

    assert_eq!(*seen.lock().unwrap(), vec![Some("a (1).mkv".to_string())]);
}

#[tokio::test]
async fn resumes_a_job_that_already_began_its_own_partial_file_is_not_a_conflict_and_is_not_renamed_again() {
    // R11
    let h = Harness::boot_with(move_rename_connection()).await;
    h.nas.seed_file(&remote("a.mkv"), 1000); // someone else's file
    h.nas.seed_file(&remote("a (1).mkv"), 300); // this job's earlier partial upload
    let src = h.local_file("a.mkv", BODY);
    let id = h.enqueue_with(
        &src,
        EnqueueArgs { rel_path: Some("a.mkv".into()), target_rel_path: Some("a (1).mkv".into()), ..EnqueueArgs::default() },
    );
    h.start();
    h.drain().await;

    assert_eq!(h.nas.put_remotes(), vec![remote("a (1).mkv")]);
    assert_eq!(h.nas.file(&remote("a (1).mkv")).unwrap().size, 1000);
    assert!(!h.nas.has(&remote("a (2).mkv")));
    assert_eq!(h.status(&id), "DONE");
    assert!(!h.local_exists(&src));
}

// The app died after the upload finished but before the source was deleted:
// the remote copy is the job's own, so the move is completed.
#[tokio::test]
async fn finishes_the_move_of_a_resumed_delete_local_job_whose_remote_copy_is_complete() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    let src = h.local_file("a.mkv", BODY);
    let id = h.enqueue_with(
        &src,
        EnqueueArgs { rel_path: Some("a.mkv".into()), target_rel_path: Some("a.mkv".into()), ..EnqueueArgs::default() },
    );
    h.start();
    h.drain().await;

    assert_eq!(h.events_of("skipped"), vec![event("skipped", &id)]);
    assert_eq!(h.status(&id), "DONE");
    assert!(h.nas.put_calls().is_empty());
    assert!(!h.local_exists(&src));
}

// ---------------------------------------------------------------------------
// deleting the local source
// ---------------------------------------------------------------------------

#[tokio::test]
async fn removes_it_through_the_recycle_bin_only_after_the_upload_completed_move() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local_file("m.mkv", BODY);
    let existed_while_uploading: Arc<Mutex<Option<bool>>> = Arc::default();
    let observed = existed_while_uploading.clone();
    let watched = src.clone();
    h.nas.script_next(move |ctx| async move {
        *observed.lock().unwrap() = Some(watched.exists());
        ctx.complete();
        Ok(())
    });
    h.enqueue(&src, "m.mkv");
    h.start();
    h.drain().await;

    assert_eq!(*existed_while_uploading.lock().unwrap(), Some(true));
    assert_eq!(h.nas.file(&remote("m.mkv")).unwrap().size, 1000);
    assert_eq!(h.trashed(), vec![src.to_string_lossy().into_owned()]);
    assert!(!h.local_exists(&src));
}

#[tokio::test]
async fn deletes_outright_when_the_recycle_bin_refuses_so_a_move_still_leaves_nothing_behind() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    h.refuse_the_bin();
    let src = h.local("m.mkv");
    h.enqueue(&src, "m.mkv");
    h.start();
    h.drain().await;

    assert!(h.trashed().is_empty());
    assert!(!h.local_exists(&src));
}

#[tokio::test]
async fn keeps_the_source_while_the_upload_is_still_running() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local("m.mkv");
    let hold = h.nas.hold_next();
    h.enqueue(&src, "m.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;
    h.run_for(2_000).await;
    assert!(h.local_exists(&src));

    hold.release();
    h.drain().await;
    assert!(!h.local_exists(&src));
}

#[tokio::test]
async fn keeps_the_source_when_the_upload_fails() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local("m.mkv");
    h.nas.fail_next(os_error_with("EACCES", "Permission denied"), 0);
    let id = h.enqueue(&src, "m.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.status(&id), "ERROR");
    assert!(h.local_exists(&src));
    assert!(h.trashed().is_empty());
}

#[tokio::test]
async fn keeps_the_source_when_the_network_drops_and_removes_it_once_the_retry_completes() {
    // R12
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local("m.mkv");
    h.nas.fail_next(os_error("ECONNRESET"), 300);
    let id = h.enqueue(&src, "m.mkv");
    h.start();
    h.until(|| h.status(&id) == "PENDING" && h.count_of("requeued") == 1).await;
    assert!(h.local_exists(&src));

    h.drain().await;
    assert_eq!(h.status(&id), "DONE");
    assert!(!h.local_exists(&src));
}

#[tokio::test]
async fn never_deletes_on_a_copy_connection() {
    // R12
    let h = Harness::boot_with(json!({ "operation": "copy", "folderMode": "mirror" })).await;
    let src = h.local("c.mkv");
    h.enqueue(&src, "c.mkv");
    h.start();
    h.drain().await;

    assert!(h.local_exists(&src));
}

#[tokio::test]
async fn mirror_clean_pruning_removes_emptied_parents_up_to_never_including_the_watched_root() {
    // R13
    let h = Harness::boot_with(mirror_clean_connection()).await;
    let src = h.local("a/b/f.mkv");
    h.enqueue(&src, "a/b/f.mkv");
    h.start();
    h.drain().await;

    assert!(!h.local_exists(&src));
    assert!(!h.local_exists(&h.watch_dir.join("a/b")));
    assert!(!h.local_exists(&h.watch_dir.join("a")));
    assert!(h.local_exists(&h.watch_dir));
}

#[tokio::test]
async fn mirror_clean_pruning_keeps_a_folder_that_still_holds_something() {
    // R13
    let h = Harness::boot_with(mirror_clean_connection()).await;
    h.local("a/other.mkv");
    let src = h.local("a/b/f.mkv");
    h.enqueue(&src, "a/b/f.mkv");
    h.start();
    h.drain().await;

    assert!(!h.local_exists(&h.watch_dir.join("a/b")));
    assert!(h.local_exists(&h.watch_dir.join("a/other.mkv")));
}

#[tokio::test]
async fn mirror_clean_pruning_keeps_the_folder_structure_when_keep_empty_dirs_is_set() {
    // R13
    let h = Harness::boot_with(json!({ "folderMode": "mirror_clean", "keepEmptyDirs": true })).await;
    let src = h.local("a/b/f.mkv");
    h.enqueue(&src, "a/b/f.mkv");
    h.start();
    h.drain().await;

    assert!(!h.local_exists(&src));
    assert!(h.local_exists(&h.watch_dir.join("a/b")));
}

#[tokio::test]
async fn mirror_clean_pruning_does_not_prune_after_a_skip_the_source_was_left_in_place() {
    // R13
    let h = Harness::boot_with(mirror_clean_connection()).await;
    h.nas.seed_file(&remote("a/b/f.mkv"), 1000);
    let src = h.local_file("a/b/f.mkv", BODY);
    h.enqueue_with(
        &src,
        EnqueueArgs { rel_path: Some("a/b/f.mkv".into()), target_rel_path: Some("a/b/f.mkv".into()), ..EnqueueArgs::default() },
    );
    h.start();
    h.drain().await;

    assert_eq!(h.count_of("skipped"), 1);
    assert!(h.local_exists(&src));
}

// ---------------------------------------------------------------------------
// cancelling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn keeps_the_job_cancelled_the_local_source_and_the_written_bytes_when_cancelled_mid_transfer() {
    // R14
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local_file("c.mkv", BODY);
    let hold = h.nas.hold_next();
    let id = h.enqueue(&src, "c.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    h.cancel(&id);
    hold.release();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Cancelled"));
    assert_eq!(h.count_of("done"), 0);
    assert_eq!(h.count_of("failed"), 0);
    assert_eq!(h.count_of("cancelled"), 1);
    assert_eq!(h.notifications_titled("Transfer complete"), 0);
    assert!(h.activity().is_empty());
    assert!(h.local_exists(&src));
}

#[tokio::test]
async fn does_not_start_the_next_job_from_the_cancelled_one_being_overwritten() {
    // R14: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let hold = h.nas.hold_next();
    let first = h.enqueue(&h.local("c1.mkv"), "c1.mkv");
    let second = h.enqueue(&h.local("c2.mkv"), "c2.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;
    h.cancel(&first);
    hold.release();
    h.drain().await;

    assert_eq!(h.status(&first), "ERROR");
    assert_eq!(h.status(&second), "DONE");
}

#[tokio::test]
async fn removes_a_cancelled_pending_job_from_the_queue_so_it_is_never_transferred() {
    // R14
    let h = Harness::boot().await;
    let id = h.enqueue(&h.local("c.mkv"), "c.mkv");
    h.cancel(&id);
    h.start();
    h.run_for(3_000).await;

    assert!(h.try_job(&id).is_none());
    assert_eq!(h.nas.connect_count(), 0);
}

#[tokio::test]
async fn stays_cancelled_when_the_cancelled_transfer_then_dies_on_a_network_error() {
    // R14
    let h = Harness::boot().await;
    h.nas.script_next(|_ctx| async move {
        real_sleep(150).await;
        Err(os_error("ECONNRESET"))
    });
    let id = h.enqueue(&h.local("c.mkv"), "c.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;
    h.cancel(&id);
    h.run_for(10_000).await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Cancelled"));
    assert_eq!(h.count_of("requeued"), 0);
    assert_eq!(h.nas.put_calls().len(), 1);
}

#[tokio::test]
async fn aborts_the_upload_in_flight_within_a_second_and_moves_on_to_the_next_job() {
    // R14: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let _never_released = h.nas.hold_next(); // only an abort ends this upload
    let first = h.enqueue(&h.local("c1.mkv"), "c1.mkv");
    let second = h.enqueue(&h.local("c2.mkv"), "c2.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    let cancelled_at = h.now();
    h.cancel(&first);
    h.until_polls(8, || h.status(&second) == "DONE").await;

    assert_eq!(h.events_of("started")[1].job_id, second);
    let job = h.job(&first);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Cancelled"));
    assert!(h.now() - cancelled_at <= 1_000 + 2 * POLL);
    assert_eq!(h.count_of("failed"), 0);
}

// ---------------------------------------------------------------------------
// failures that end the job
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fails_on_bad_credentials_without_backing_off_keeping_the_local_file() {
    // R18 R24
    let h = Harness::boot().await;
    h.nas.fail_connections(TransferError::message("All configured authentication methods failed"));
    let src = h.local("a.mkv");
    let id = h.enqueue(&src, "a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.events_of("failed"), vec![event_with_message("failed", &id, "Authentication failed")]);
    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Authentication failed"));
    assert!(h.notification("Transfer failed", "a.mkv: Authentication failed"));
    let activity = h.activity();
    assert_eq!((activity[0]["type"].as_str(), activity[0]["level"].as_str(), activity[0]["connectionId"].as_str()), (Some("upload"), Some("error"), Some("conn-1")));
    assert!(h.local_exists(&src));

    // no backoff: the next job is picked up on the very next poll
    h.nas.allow_connections();
    let next = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.advance_time(POLL).await;
    h.until_polls(2, || h.status(&next) == "DONE").await;
}

#[tokio::test]
async fn fails_with_the_remote_full_error_keeps_the_source_and_goes_on_to_the_next_job() {
    // R18
    let h = Harness::boot_with(move_connection()).await;
    let src = h.local("big.mkv");
    h.nas.fail_next(TransferError::sftp(4, "No space left on device"), 300);
    let id = h.enqueue(&src, "big.mkv");
    let next = h.enqueue(&h.local("small.mkv"), "small.mkv");
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "No space left on device"));
    assert!(h.local_exists(&src));
    assert_eq!(h.status(&next), "DONE");
}

#[tokio::test]
async fn fails_when_the_local_file_vanished_before_the_upload() {
    // R18
    let h = Harness::boot().await;
    let src = h.local("gone.mkv");
    let id = h.enqueue(&src, "gone.mkv");
    std::fs::remove_file(&src).unwrap();
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Source file not found"));
    assert!(h.nas.put_calls().is_empty());
    assert_eq!(h.count_of("failed"), 1);
    assert!(h.notification("Transfer failed", "gone.mkv: Source file not found"));
}

#[tokio::test]
async fn fails_a_job_whose_connection_was_deleted() {
    // R4
    let h = Harness::boot().await;
    let id = h.enqueue_for(&h.local("a.mkv"), "a.mkv", "deleted-connection");
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Connection not found or deleted."));
    assert_eq!(h.nas.connect_count(), 0);
}

#[tokio::test]
async fn fails_a_job_whose_connection_type_has_no_backend() {
    // R4
    let h = Harness::boot_connections(vec![json!({ "id": "conn-x", "type": "ftp", "name": "Old" })]).await;
    let id = h.enqueue_for(&h.local("a.mkv"), "a.mkv", "conn-x");
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Backend init failed: Unknown connection type: \"ftp\""));
}

async fn maps_to_a_short_message_and_does_not_retry(thrown: TransferError, expected: &str) {
    // R18
    let h = Harness::boot().await;
    h.nas.fail_next(thrown, 0);
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", expected));
    assert_eq!(h.count_of("requeued"), 0);
}

#[tokio::test]
async fn maps_a_permission_error_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(os_error_with("EACCES", "Permission denied"), "Permission denied").await;
}

#[tokio::test]
async fn maps_a_missing_remote_folder_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(TransferError::message("No such file"), "Remote path not found").await;
}

#[tokio::test]
async fn maps_a_vanished_source_reported_by_the_transport_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(os_error_with("ENOENT", "ENOENT: no such file"), "Source file not found").await;
}

#[tokio::test]
async fn maps_a_timeout_message_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(TransferError::message("Operation timed out"), "Connection timed out").await;
}

#[tokio::test]
async fn maps_an_sftp_failure_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(TransferError::sftp(4, "Failure"), "Failure").await;
}

#[tokio::test]
async fn maps_a_long_message_to_a_short_user_facing_message_and_does_not_retry() {
    maps_to_a_short_message_and_does_not_retry(TransferError::message("x".repeat(90)), &format!("{}\u{2026}", "x".repeat(57))).await;
}

// ---------------------------------------------------------------------------
// network failures requeue instead of failing
// ---------------------------------------------------------------------------

// CURRENT BEHAVIOUR, questionable (Q3): a refused connection is a network
// error, so the job waits forever instead of ending as "Connection refused".
#[tokio::test]
async fn requeues_a_refused_connection_and_succeeds_once_the_nas_answers() {
    // R15
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error_with("ECONNREFUSED", "connect ECONNREFUSED 10.0.0.1:22"));
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.until(|| h.count_of("requeued") == 1).await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.progress), ("PENDING", 0.0));
    assert_eq!(h.count_of("failed"), 0);
    assert!(h.notifications().is_empty());

    h.nas.allow_connections();
    h.drain_polls(60).await;
    assert_eq!(h.status(&id), "DONE");
}

#[tokio::test]
async fn requeues_a_mid_transfer_disconnect_and_the_retry_replaces_the_partial_file_at_the_same_path() {
    // R15 R19
    let h = Harness::boot().await;
    h.nas.fail_next(os_error("ECONNRESET"), 300);
    let id = h.enqueue(&h.local_file("a.mkv", BODY), "a.mkv");
    h.start();
    h.until(|| h.count_of("requeued") == 1).await;

    let job = h.job(&id);
    assert_eq!((job.status.as_str(), job.progress, job.target_rel_path.as_deref()), ("PENDING", 0.0, Some("a.mkv")));
    assert_eq!(h.nas.file(&remote("a.mkv")).unwrap().size, 300);

    h.drain_polls(60).await;
    assert_eq!(h.status(&id), "DONE");
    assert_eq!(h.nas.file(&remote("a.mkv")).unwrap().size, 1000);
    assert_eq!(h.count_of("done"), 1);
    assert_eq!(h.count_of("failed"), 0);
}

#[tokio::test]
async fn retries_a_renamed_upload_at_the_name_it_already_chose_never_2() {
    // R11 R19
    let h = Harness::boot_with(move_rename_connection()).await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    h.nas.fail_next(os_error("ECONNRESET"), 300);
    let src = h.local_file("a.mkv", BODY);
    let id = h.enqueue(&src, "a.mkv");
    h.start();
    h.drain_polls(60).await;

    assert_eq!(h.status(&id), "DONE");
    assert_eq!(h.nas.file(&remote("a (1).mkv")).unwrap().size, 1000);
    assert!(!h.nas.has(&remote("a (2).mkv")));
    assert_eq!(h.events_of("done")[0].landed_name.as_deref(), Some("a (1).mkv"));
    assert!(!h.local_exists(&src));
}

async fn a_failure_with_is_requeued(thrown: TransferError) {
    // R15
    let h = Harness::boot().await;
    h.nas.fail_next(thrown, 0);
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.until(|| h.count_of("requeued") == 1).await;

    assert_eq!(h.status(&id), "PENDING");
    assert_eq!(h.count_of("failed"), 0);
}

macro_rules! network_code_tests {
    ($($name:ident => $code:expr),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() {
                a_failure_with_is_requeued(os_error($code)).await;
            }
        )*
    };
}

network_code_tests! {
    treats_code_abort_err_as_a_network_failure => "ABORT_ERR",
    treats_code_econnreset_as_a_network_failure => "ECONNRESET",
    treats_code_econnrefused_as_a_network_failure => "ECONNREFUSED",
    treats_code_econnaborted_as_a_network_failure => "ECONNABORTED",
    treats_code_etimedout_as_a_network_failure => "ETIMEDOUT",
    treats_code_epipe_as_a_network_failure => "EPIPE",
    treats_code_ehostunreach_as_a_network_failure => "EHOSTUNREACH",
    treats_code_ehostdown_as_a_network_failure => "EHOSTDOWN",
    treats_code_enetunreach_as_a_network_failure => "ENETUNREACH",
    treats_code_enetdown_as_a_network_failure => "ENETDOWN",
    treats_code_enotfound_as_a_network_failure => "ENOTFOUND",
    treats_code_eai_again_as_a_network_failure => "EAI_AGAIN",
}

macro_rules! network_message_tests {
    ($($name:ident => $message:expr),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() {
                a_failure_with_is_requeued(TransferError::message($message)).await;
            }
        )*
    };
}

network_message_tests! {
    treats_the_message_keepalive_timeout_as_a_network_failure => "Keepalive timeout",
    treats_the_message_timed_out_while_waiting_for_handshake_as_a_network_failure => "Timed out while waiting for handshake",
    treats_the_message_no_response_from_server_as_a_network_failure => "No response from server",
    treats_the_message_not_connected_as_a_network_failure => "Not connected",
    treats_the_message_connection_lost_as_a_network_failure => "Connection lost",
    treats_the_message_channel_open_failure_as_a_network_failure => "Channel open failure",
}

// ---------------------------------------------------------------------------
// backoff
// ---------------------------------------------------------------------------

fn gaps(h: &Harness) -> Vec<i64> {
    let connects = h.nas.connects();
    connects.windows(2).map(|pair| pair[1].at - pair[0].at).collect()
}

#[tokio::test]
async fn waits_5_s_doubling_per_consecutive_failure_up_to_a_minute() {
    // R15
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error("ECONNRESET"));
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.run_for(210_000).await;

    let observed: Vec<i64> = gaps(&h).into_iter().take(6).collect();
    let expected = [5_000, 10_000, 20_000, 40_000, 60_000, 60_000];
    assert_eq!(observed.len(), 6);
    for (index, gap) in observed.iter().enumerate() {
        assert!(*gap >= expected[index], "gap {index} was {gap}");
        assert!(*gap < expected[index] + 2 * POLL, "gap {index} was {gap}");
    }
}

#[tokio::test]
async fn starts_over_at_5_s_after_a_transfer_completes() {
    // R16
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error("ECONNRESET"));
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.run_for(20_000).await; // two failures: next wait is 20 s
    h.nas.allow_connections();
    h.drain_polls(60).await;

    h.nas.fail_connections(os_error("ECONNRESET"));
    h.enqueue(&h.local("b.mkv"), "b.mkv");
    let before = h.nas.connect_count();
    h.run_for(20_000).await;

    let second: Vec<_> = h.nas.connects().into_iter().skip(before).collect();
    assert!(second.len() >= 2);
    let gap = second[1].at - second[0].at;
    assert!(gap >= 5_000, "gap was {gap}");
    assert!(gap < 5_000 + 2 * POLL, "gap was {gap}");
}

#[tokio::test]
async fn resets_after_a_skip_too() {
    // R16
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error("ECONNRESET"));
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.run_for(20_000).await;
    h.nas.allow_connections();
    h.nas.seed_file(&remote("a.mkv"), 1000);
    h.drain_polls(60).await;
    assert_eq!(h.count_of("skipped"), 1);

    h.nas.fail_connections(os_error("ECONNRESET"));
    h.enqueue(&h.local("b.mkv"), "b.mkv");
    let before = h.nas.connect_count();
    h.run_for(20_000).await;
    let second: Vec<_> = h.nas.connects().into_iter().skip(before).collect();
    assert!(second[1].at - second[0].at < 5_000 + 2 * POLL);
}

#[tokio::test]
async fn does_not_back_off_after_a_job_fails_for_a_non_network_reason() {
    // R18
    let h = Harness::boot().await;
    h.nas.fail_next(os_error_with("EACCES", "Permission denied"), 0);
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    let next = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.start();
    h.until_polls(4, || h.status(&next) == "DONE").await;
}

#[tokio::test]
async fn backs_off_only_the_unreachable_connection_the_others_keep_transferring() {
    // R15
    let h = Harness::boot_connections(vec![]).await;
    h.add_connection(nas_connection(&h.watch_dir, &json!({})));
    h.add_connection(json!({
        "id": "conn-2", "type": "sftp", "name": "Backup",
        "sftp": { "host": "other.local", "port": 22, "username": "u", "password": "p", "remotePath": "/b" },
    }));
    h.nas.fail_host("nas.local", os_error("ECONNRESET"));
    let stuck = h.enqueue_for(&h.local("a.mkv"), "a.mkv", "conn-1");
    let other = h.enqueue_for(&h.local("b.mkv"), "b.mkv", "conn-2");
    h.start();
    h.run_for(40_000).await;

    assert_eq!(h.status(&other), "DONE");
    assert_eq!(h.status(&stuck), "PENDING");
}

#[tokio::test]
async fn interrupt_clears_the_wait_so_the_retry_happens_on_the_next_poll() {
    // R17
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error("ECONNRESET"));
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.run_for(16_000).await; // three failures: next wait is 20 s
    h.nas.allow_connections();
    let interrupted_at = h.now();
    h.interrupt("resume from sleep");
    h.until_polls(4, || h.status(&id) == "DONE").await;

    assert!(h.now() - interrupted_at <= 3 * POLL);
}

#[tokio::test]
async fn interrupt_while_idle_changes_nothing_but_the_wait() {
    // R17
    let h = Harness::boot().await;
    h.interrupt("resume from sleep");
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    assert_eq!(h.status(&id), "DONE");
    assert_eq!(h.count_of("requeued"), 0);
}

// ---------------------------------------------------------------------------
// interrupting a transfer in flight
// ---------------------------------------------------------------------------

#[tokio::test]
async fn aborts_it_requeues_without_any_wait_and_retries_at_once() {
    // R17
    let h = Harness::boot().await;
    let hold = h.nas.hold_next(); // the first attempt hangs on a dead link
    let id = h.enqueue(&h.local_file("a.mkv", BODY), "a.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    let interrupted_at = h.now();
    h.interrupt("resume from sleep");
    h.until_polls(6, || h.status(&id) == "DONE").await;

    assert!(h.now() - interrupted_at <= 5 * POLL);
    assert_eq!(h.count_of("requeued"), 1);
    assert_eq!(h.count_of("failed"), 0);
    assert_eq!(h.nas.connect_count(), 2);
    assert!(h.nas.connect_ends() >= 1, "the dead link was closed");
    assert_eq!(h.nas.file(&remote("a.mkv")).unwrap().size, 1000);
    hold.release();
}

// ---------------------------------------------------------------------------
// start, stop, pause, resume
// ---------------------------------------------------------------------------

#[tokio::test]
async fn does_nothing_until_started() {
    // R2
    let h = Harness::boot().await;
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.run_for(3_000).await;

    assert_eq!(h.status(&id), "PENDING");
    assert_eq!(h.nas.connect_count(), 0);
}

#[tokio::test]
async fn starting_twice_does_not_transfer_a_job_twice() {
    // R2
    let h = Harness::boot().await;
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.start();
    h.drain().await;
    h.run_for(3_000).await;

    assert_eq!(h.nas.put_calls().len(), 1);
    assert_eq!(h.count_of("done"), 1);
}

#[tokio::test]
async fn does_not_dequeue_while_paused_and_carries_on_after_resume() {
    // R2
    let h = Harness::boot().await;
    h.pause();
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.run_for(3_000).await;
    assert_eq!(h.status(&id), "PENDING");

    h.resume();
    h.drain().await;
    assert_eq!(h.status(&id), "DONE");
}

#[tokio::test]
async fn lets_the_transfer_in_flight_finish_when_paused_then_holds_the_rest() {
    // R2: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let hold = h.nas.hold_next();
    let first = h.enqueue(&h.local("a.mkv"), "a.mkv");
    let second = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    h.pause();
    hold.release();
    h.until(|| h.status(&first) == "DONE").await;
    h.run_for(3_000).await;

    assert_eq!(h.status(&second), "PENDING");
}

#[tokio::test]
async fn lets_the_transfer_in_flight_finish_when_stopped_then_dequeues_nothing_more() {
    // R2: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let hold = h.nas.hold_next();
    let first = h.enqueue(&h.local("a.mkv"), "a.mkv");
    let second = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    h.stop();
    hold.release();
    h.until(|| h.status(&first) == "DONE").await;
    h.run_for(3_000).await;

    assert_eq!(h.status(&second), "PENDING");

    h.start();
    h.drain().await;
    assert_eq!(h.status(&second), "DONE");
}

// ---------------------------------------------------------------------------
// the app quitting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn re_queues_a_transfer_cut_off_by_quitting_and_finishes_it_after_the_restart() {
    // R20
    let mut h = Harness::boot_with(move_connection()).await;
    let src = h.local_file("q.mkv", BODY);
    h.nas.script_next(|ctx| async move {
        ctx.write_partial(300);
        ctx.step(300);
        std::future::pending().await // the process dies here
    });
    let id = h.enqueue(&src, "q.mkv");
    h.start();
    h.until(|| h.nas.has(&remote("q.mkv"))).await; // bytes are flowing
    assert_eq!(h.status(&id), "TRANSFERRING");

    let restarted = h.restart().await;
    let job = restarted.job(&id);
    assert_eq!((job.status.as_str(), job.src_path.as_str()), ("PENDING", src.to_string_lossy().as_ref()));
    assert!(restarted.local_exists(&src));

    restarted.start();
    restarted.drain().await;
    assert_eq!(restarted.status(&id), "DONE");
    assert_eq!(restarted.nas.file(&remote("q.mkv")).unwrap().size, 1000);
    assert!(!restarted.local_exists(&src));
}

#[tokio::test]
async fn keeps_pending_jobs_and_does_not_repeat_finished_ones() {
    // R20
    let mut h = Harness::boot().await;
    let done = h.enqueue(&h.local("done.mkv"), "done.mkv");
    h.start();
    h.drain().await;
    h.stop();
    let waiting = h.enqueue(&h.local("waiting.mkv"), "waiting.mkv");

    let restarted = h.restart().await;
    assert_eq!(restarted.status(&done), "DONE");
    assert_eq!(restarted.status(&waiting), "PENDING");

    restarted.start();
    restarted.drain().await;
    assert_eq!(restarted.nas.put_remotes(), vec![remote("done.mkv"), remote("waiting.mkv")]);
}

#[tokio::test]
async fn persists_the_path_an_upload_resolved_to_so_the_restarted_job_resumes_there() {
    // R11 R20
    let mut h = Harness::boot_with(move_rename_connection()).await;
    h.nas.seed_file(&remote("a.mkv"), 1000);
    h.nas.script_next(|ctx| async move {
        ctx.write_partial(300);
        std::future::pending().await
    });
    let id = h.enqueue(&h.local_file("a.mkv", BODY), "a.mkv");
    h.start();
    h.until(|| h.count_of("started") == 1).await;
    h.until(|| h.nas.has(&remote("a (1).mkv"))).await;

    let restarted = h.restart().await;
    let job = restarted.job(&id);
    assert_eq!((job.status.as_str(), job.target_rel_path.as_deref()), ("PENDING", Some("a (1).mkv")));

    restarted.start();
    restarted.drain().await;
    assert_eq!(restarted.nas.file(&remote("a (1).mkv")).unwrap().size, 1000);
    assert!(!restarted.nas.has(&remote("a (2).mkv")));
}

// ---------------------------------------------------------------------------
// how the link to the NAS is opened
// ---------------------------------------------------------------------------

#[tokio::test]
async fn connects_with_the_connection_settings_a_10_s_ready_timeout_and_without_pinning_host_keys() {
    // R8
    let h = Harness::boot().await;
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    let connect = &h.nas.connects()[0];
    assert_eq!((connect.host.as_str(), connect.port, connect.username.as_str()), ("nas.local", 22, "user"));
    assert_eq!(connect.options, LinkOptions { ready_timeout_ms: 10_000, pin_host_keys: false });
}

// A characterisation of the existing login code the transfer link reuses: it
// passes as soon as it is written.
#[tokio::test]
async fn sends_keepalives_every_10_s_and_gives_up_after_3_missed_so_a_dead_link_is_noticed() {
    // R8
    assert_eq!(KEEPALIVE_INTERVAL, Duration::from_secs(10));
    assert_eq!(KEEPALIVE_MAX, 3);
    let target = SshTarget::from_connection(&json!({
        "type": "sftp",
        "sftp": { "host": "nas.local", "username": "user", "password": " secret " },
    }))
    .unwrap();
    assert_eq!((target.host.as_str(), target.port, target.username.as_str(), target.password.as_deref()), ("nas.local", 22, "user", Some("secret")));
}

// ---------------------------------------------------------------------------
// the SSH connection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn carries_a_whole_batch_on_one_connection() {
    // R21
    let h = Harness::boot().await;
    let ids: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|name| h.enqueue(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"))).collect();
    h.start();
    h.drain().await;

    assert!(ids.iter().all(|id| h.status(id) == "DONE"));
    assert_eq!(h.nas.connect_count(), 1);
    assert_eq!(h.nas.put_calls().len(), 5);
}

#[tokio::test]
async fn keeps_one_connection_per_configured_connection_never_shared_between_them() {
    // R21
    let h = Harness::boot().await;
    let mut other = other_connection();
    other["localFolder"] = json!(h.watch_dir.to_string_lossy());
    h.add_connection(other);
    for name in ["a", "b", "c", "d"] {
        let connection = if name < "c" { "conn-1" } else { "conn-2" };
        h.enqueue_for(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"), connection);
    }
    h.enqueue_for(&h.local("e.mkv"), "e.mkv", "conn-1");
    h.start();
    h.drain().await;

    let mut hosts: Vec<String> = h.nas.connects().into_iter().map(|connect| connect.host).collect();
    hosts.sort();
    assert_eq!(hosts, vec!["nas.local", "other.local"]);
    assert!(h.jobs().iter().all(|job| job.status.as_str() == "DONE"));
}

#[tokio::test]
async fn closes_the_connection_after_30_s_without_a_job_and_the_next_job_opens_a_new_one() {
    // R22
    let h = Harness::boot().await;
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    h.run_for(25_000).await;
    assert_eq!(h.nas.open_links(), 1);
    h.run_for(6_000 + 2 * POLL).await;
    assert_eq!(h.nas.open_links(), 0);

    let next = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.until(|| h.status(&next) == "DONE").await;
    assert_eq!(h.nas.connect_count(), 2);
}

#[tokio::test]
async fn keeps_an_idle_connection_open_while_jobs_keep_arriving() {
    // R22
    let h = Harness::boot().await;
    h.start();
    for name in ["a", "b", "c"] {
        let id = h.enqueue(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"));
        h.until(|| h.status(&id) == "DONE").await;
        h.run_for(20_000).await;
    }
    assert_eq!(h.nas.connect_count(), 1);
}

#[tokio::test]
async fn closes_the_connection_on_stop() {
    // R22
    let h = Harness::boot().await;
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;
    assert_eq!(h.nas.open_links(), 1);

    h.stop();
    h.run_for(POLL).await;
    assert_eq!(h.nas.open_links(), 0);
}

#[tokio::test]
async fn reopens_a_connection_that_dropped_mid_batch_and_retries_the_job_it_was_carrying() {
    // R23: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let ids: Vec<String> = ["a", "b", "c"].iter().map(|name| h.enqueue(&h.local_file(&format!("{name}.mkv"), BODY), &format!("{name}.mkv"))).collect();
    h.nas.script_next(|ctx| async move {
        ctx.complete();
        Ok(())
    });
    let nas = h.nas.clone();
    h.nas.script_next(move |ctx| async move {
        ctx.write_partial(400);
        ctx.step(400);
        nas.drop_all();
        Err(os_error("ECONNRESET"))
    });
    h.start();
    h.drain_polls(60).await;

    assert!(ids.iter().all(|id| h.status(id) == "DONE"));
    let requeued: Vec<String> = h.events_of("requeued").into_iter().map(|record| record.job_id).collect();
    assert_eq!(requeued, vec![ids[1].clone()]);
    assert_eq!(h.count_of("failed"), 0);
    assert_eq!(h.nas.connect_count(), 2);
    assert_eq!(h.nas.file(&remote("b.mkv")).unwrap().size, 1000);
}

#[tokio::test]
async fn requeues_a_job_whose_connection_closed_under_it_without_any_error_reaching_the_upload() {
    // R23: one transfer at a time is what this test describes
    let h = Harness::boot().await;
    h.set_concurrency(Some(1.0));
    let _never_replied = h.nas.hold_next(); // the server went away mid-request: this reply never comes
    let ids: Vec<String> = ["a", "b"].iter().map(|name| h.enqueue(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"))).collect();
    h.start();
    h.until(|| h.count_of("started") == 1).await;

    let dropped_at = h.now();
    h.nas.drop_all();
    h.until_polls(4, || h.count_of("requeued") == 1).await;
    assert!(h.now() - dropped_at <= 2 * POLL);
    h.drain_polls(60).await;

    assert!(ids.iter().all(|id| h.status(id) == "DONE"));
    assert_eq!(h.count_of("failed"), 0);
    assert_eq!(h.nas.connect_count(), 2);
}

#[tokio::test]
async fn never_reuses_a_connection_after_an_upload_on_it_failed_with_a_network_error() {
    // R23
    let h = Harness::boot().await;
    h.nas.fail_next(os_error("EPIPE"), 0); // the link is broken, though nothing reported a close
    let id = h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain_polls(60).await;

    assert_eq!(h.status(&id), "DONE");
    assert_eq!(h.nas.connect_count(), 2);
    assert_eq!(h.nas.open_links(), 1);
}

#[tokio::test]
async fn replaces_a_connection_the_server_closed_while_idle_without_failing_or_requeueing_the_next_job() {
    // R23
    let h = Harness::boot().await;
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    h.nas.drop_all();
    let next = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.until_polls(4, || h.status(&next) == "DONE").await;

    assert_eq!(h.count_of("requeued"), 0);
    assert_eq!(h.count_of("failed"), 0);
    assert_eq!(h.nas.connect_count(), 2);
}

#[tokio::test]
async fn fails_every_pending_job_of_the_connection_after_one_rejected_login() {
    // R24
    let h = Harness::boot().await;
    let mut other = other_connection();
    other["localFolder"] = json!(h.watch_dir.to_string_lossy());
    h.add_connection(other);
    h.nas.fail_host("nas.local", TransferError::message("All configured authentication methods failed"));
    let mine: Vec<String> = ["a", "b", "c"].iter().map(|name| h.enqueue(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"))).collect();
    let theirs = h.enqueue_for(&h.local("d.mkv"), "d.mkv", "conn-2");
    h.start();
    h.drain().await;

    for id in &mine {
        let job = h.job(id);
        assert_eq!((job.status.as_str(), job.error_msg.as_str()), ("ERROR", "Authentication failed"));
    }
    assert_eq!(h.nas.connects_to("nas.local"), 1);
    assert_eq!(h.status(&theirs), "DONE");
    assert_eq!(h.count_of("requeued"), 0);
}

#[tokio::test]
async fn tries_again_for_a_job_queued_after_a_rejected_login() {
    // R24
    let h = Harness::boot().await;
    h.nas.fail_connections(TransferError::message("All configured authentication methods failed"));
    h.enqueue(&h.local("a.mkv"), "a.mkv");
    h.start();
    h.drain().await;

    h.nas.allow_connections(); // the password was corrected
    let next = h.enqueue(&h.local("b.mkv"), "b.mkv");
    h.until_polls(4, || h.status(&next) == "DONE").await;
    assert_eq!(h.nas.connect_count(), 2);
}

// ---------------------------------------------------------------------------
// draining and running several transfers at once
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drains_a_full_queue_back_to_back_with_no_poll_between_jobs() {
    // R25
    let h = Harness::boot().await;
    let ids: Vec<String> = (0..12).map(|index| h.enqueue(&h.local(&format!("f{index}.mkv")), &format!("f{index}.mkv"))).collect();
    h.start();
    h.until_polls(1, || ids.iter().all(|id| h.status(id) == "DONE")).await;
    assert_eq!(h.nas.put_calls().len(), 12);
}

#[tokio::test]
async fn starts_a_job_enqueued_while_idle_at_once() {
    // R25
    let h = Harness::boot().await;
    h.start();
    h.run_for(2_000).await;
    let id = h.enqueue(&h.local("late.mkv"), "late.mkv");
    h.until_polls(1, || h.status(&id) == "DONE").await;
}

#[tokio::test]
async fn runs_four_transfers_at_once_by_default_and_starts_the_fifth_when_one_ends() {
    // R26
    let h = Harness::boot().await;
    let holds: Vec<Hold> = (0..5).map(|_| h.nas.hold_next()).collect();
    let ids: Vec<String> = (0..5).map(|index| h.enqueue(&h.local(&format!("p{index}.mkv")), &format!("p{index}.mkv"))).collect();
    h.start();
    h.until_polls(2, || h.count_of("started") == 4).await;
    h.run_for(2 * POLL).await;
    assert_eq!(h.count_of("started"), 4);
    assert_eq!(h.status(&ids[4]), "PENDING");
    assert_eq!(h.nas.connect_count(), 1);

    holds[0].release();
    h.until_polls(2, || h.count_of("started") == 5).await;
    for hold in &holds[1..] {
        hold.release();
    }
    h.drain().await;
    assert!(ids.iter().all(|id| h.status(id) == "DONE"));
}

async fn runs_this_many_at_once(setting: Option<f64>, expected: usize) {
    // R26
    let h = Harness::boot().await;
    h.set_concurrency(setting);
    let holds: Vec<Hold> = (0..10).map(|_| h.nas.hold_next()).collect();
    for index in 0..10 {
        h.enqueue(&h.local(&format!("s{index}.mkv")), &format!("s{index}.mkv"));
    }
    h.start();
    h.run_for(3 * POLL).await;
    assert_eq!(h.count_of("started"), expected);
    for hold in &holds {
        hold.release();
    }
    h.drain().await;
}

#[tokio::test]
async fn with_transfer_concurrency_1_runs_1_at_once() {
    runs_this_many_at_once(Some(1.0), 1).await;
}

#[tokio::test]
async fn with_transfer_concurrency_2_runs_2_at_once() {
    runs_this_many_at_once(Some(2.0), 2).await;
}

#[tokio::test]
async fn with_transfer_concurrency_8_runs_8_at_once() {
    runs_this_many_at_once(Some(8.0), 8).await;
}

#[tokio::test]
async fn with_transfer_concurrency_20_runs_8_at_once() {
    runs_this_many_at_once(Some(20.0), 8).await;
}

#[tokio::test]
async fn with_transfer_concurrency_0_runs_1_at_once() {
    runs_this_many_at_once(Some(0.0), 1).await;
}

#[tokio::test]
async fn with_transfer_concurrency_minus_3_runs_1_at_once() {
    runs_this_many_at_once(Some(-3.0), 1).await;
}

// The setting arrives as text ("many"): not a number, so the default.
#[tokio::test]
async fn with_transfer_concurrency_many_runs_4_at_once() {
    runs_this_many_at_once(None, 4).await;
}

#[tokio::test]
async fn reports_the_progress_of_each_job_under_its_own_id() {
    // R26
    let h = Harness::boot().await;
    let ids: Vec<String> = ["a", "b", "c"].iter().map(|name| h.enqueue(&h.local(&format!("{name}.mkv")), &format!("{name}.mkv"))).collect();
    h.start();
    h.drain().await;
    for id in &ids {
        let last = h.events_of("progress").into_iter().rfind(|record| &record.job_id == id).unwrap().tick.unwrap();
        assert_eq!((last.percent, last.total_bytes), (100, 1000));
    }
}

#[tokio::test]
async fn never_runs_two_jobs_for_the_same_remote_path_at_once() {
    // R26
    let h = Harness::boot().await;
    let hold = h.nas.hold_for(&remote("same.mkv"));
    let first = h.enqueue(&h.local_file("same.mkv", &"a".repeat(500)), "same.mkv");
    let second = h.enqueue(&h.local_file("sub/same.mkv", &"b".repeat(700)), "same.mkv");
    let other = h.enqueue(&h.local("other.mkv"), "other.mkv");
    h.start();
    h.until_polls(2, || h.status(&other) == "DONE").await;
    assert_eq!(h.status(&first), "TRANSFERRING");
    assert_eq!(h.status(&second), "PENDING");

    hold.release();
    h.drain().await;
    assert_eq!(h.status(&second), "DONE");
    assert_eq!(h.nas.file(&remote("same.mkv")).unwrap().size, 700);
}

#[tokio::test]
async fn pause_stops_new_jobs_and_lets_every_running_one_finish() {
    // R2 R26
    let h = Harness::boot().await;
    let holds: Vec<Hold> = (0..3).map(|_| h.nas.hold_next()).collect();
    let ids: Vec<String> = (0..6).map(|index| h.enqueue(&h.local(&format!("q{index}.mkv")), &format!("q{index}.mkv"))).collect();
    h.set_concurrency(Some(3.0));
    h.start();
    h.until_polls(2, || h.count_of("started") == 3).await;
    h.pause();
    for hold in &holds {
        hold.release();
    }
    h.run_for(5_000).await;

    assert!(ids[..3].iter().all(|id| h.status(id) == "DONE"));
    assert!(ids[3..].iter().all(|id| h.status(id) == "PENDING"));
    h.resume();
    h.drain().await;
    assert!(h.jobs().iter().all(|job| job.status.as_str() == "DONE"));
}

#[tokio::test]
async fn cancelling_one_running_job_leaves_the_others_running() {
    // R26
    let h = Harness::boot().await;
    let holds: Vec<Hold> = (0..3).map(|index| h.nas.hold_for(&remote(&format!("k{index}.mkv")))).collect();
    let ids: Vec<String> = (0..3).map(|index| h.enqueue(&h.local(&format!("k{index}.mkv")), &format!("k{index}.mkv"))).collect();
    h.start();
    h.until_polls(2, || h.count_of("started") == 3).await;
    h.cancel(&ids[1]);
    h.run_for(2 * POLL).await;
    let cancelled = h.job(&ids[1]);
    assert_eq!((cancelled.status.as_str(), cancelled.error_msg.as_str()), ("ERROR", "Cancelled"));
    assert_eq!(h.status(&ids[0]), "TRANSFERRING");
    assert_eq!(h.status(&ids[2]), "TRANSFERRING");

    holds[0].release();
    holds[2].release();
    h.drain().await;
    assert_eq!(h.status(&ids[0]), "DONE");
    assert_eq!(h.status(&ids[2]), "DONE");
}

#[tokio::test]
async fn deletes_each_moved_source_only_after_its_own_upload_completed() {
    // R12 R26
    let h = Harness::boot_with(move_connection()).await;
    let hold_slow = h.nas.hold_for(&remote("slow.mkv"));
    let slow = h.local_file("slow.mkv", BODY);
    let fast = h.local_file("fast.mkv", BODY);
    h.enqueue(&slow, "slow.mkv");
    let fast_id = h.enqueue(&fast, "fast.mkv");
    h.start();
    h.until_polls(2, || h.status(&fast_id) == "DONE").await;
    h.run_for(POLL).await;

    assert!(!h.local_exists(&fast));
    assert!(h.local_exists(&slow));
    hold_slow.release();
    h.drain().await;
    assert!(!h.local_exists(&slow));
}

#[tokio::test]
async fn backs_every_worker_of_a_failing_connection_off_together_instead_of_each_retrying() {
    // R15
    let h = Harness::boot().await;
    h.nas.fail_connections(os_error("ECONNRESET"));
    for index in 0..6 {
        h.enqueue(&h.local(&format!("b{index}.mkv")), &format!("b{index}.mkv"));
    }
    h.start();
    h.run_for(4_000).await;
    assert_eq!(h.nas.connect_count(), 1);
    h.run_for(3_000).await;
    assert_eq!(h.nas.connect_count(), 2);
}

#[tokio::test]
async fn recovers_every_job_when_the_shared_connection_drops_under_several_transfers() {
    // R23 R26
    let h = Harness::boot().await;
    for _ in 0..4 {
        h.nas.hold_next();
    }
    let ids: Vec<String> = (0..6).map(|index| h.enqueue(&h.local(&format!("d{index}.mkv")), &format!("d{index}.mkv"))).collect();
    h.start();
    h.until_polls(2, || h.count_of("started") == 4).await;
    h.nas.drop_all();
    h.drain_polls(60).await;

    assert!(ids.iter().all(|id| h.status(id) == "DONE"));
    assert_eq!(h.count_of("failed"), 0);
}
