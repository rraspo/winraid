//! The Tauri surface of the queue: which commands and events the renderer
//! needs, what the pure parts of each handler answer (the `queue:*` handlers
//! of `electron/main.js`), and how the watcher hands detected files to the
//! engine.
//!
//! Two kinds of test live here. Some pass today and keep the surface honest:
//! every `queue:` channel in the generated preload manifest has a stub, the
//! `activity:` domain is already served, the stubs answer `NOT_PORTED`. Some
//! fail today and pass when the port lands: every queue command is on the
//! ported list, and the handlers answer as the Electron ones do.

mod transfer_common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;
use transfer_common::*;
use winraid_lib::commands::PORTED;
use winraid_lib::transfer::commands::{
    queue_clear_done, queue_clear_stale, queue_command_stub, queue_drop_upload, queue_enqueue_batch, queue_list, queue_reduce_completed, queue_remove, queue_retry, queue_stats,
    QUEUE_COMMANDS, QUEUE_EVENTS,
};
use winraid_lib::transfer::queue::{queue_file, EnqueueOptions, JobQueue, JobUpdate, QueueDeps, QueueStore};
use winraid_lib::transfer::queue_data::JobStatus;
use winraid_lib::transfer::sink::{already_transferred, EngineSink, SinkHooks};
use winraid_lib::watcher::service::{ConnectionFn, FileReady, FileReadySink};

const MANIFEST: &str = include_str!("../../src/platform/preloadManifest.json");

fn queue_in(dir: &Path, clock: &Arc<ManualClock>) -> Arc<JobQueue> {
    let counter: Arc<Mutex<u32>> = Arc::default();
    JobQueue::open(
        queue_file(dir),
        QueueDeps {
            clock: clock.clone(),
            new_id: Arc::new(move || {
                let mut next = counter.lock().unwrap();
                *next += 1;
                format!("id-{next}")
            }),
            log: Arc::new(|_level, _message| {}),
        },
    )
}

fn plain_options(connection: &str) -> EnqueueOptions {
    EnqueueOptions { connection_id: Some(connection.to_string()), ..EnqueueOptions::default() }
}

// ---------------------------------------------------------------------------
// the surface
// ---------------------------------------------------------------------------

/// `(kind, channel, command)` of every renderer entry point in the manifest.
fn manifest_entries() -> Vec<(String, String, Option<String>)> {
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    manifest
        .as_array()
        .unwrap()
        .iter()
        // A synchronous entry (`getPathForFile`) has no channel.
        .filter_map(|entry| {
            Some((
                entry.get("kind")?.as_str()?.to_string(),
                entry.get("channel")?.as_str()?.to_string(),
                entry.get("command").and_then(Value::as_str).map(str::to_string),
            ))
        })
        .collect()
}

#[test]
fn declares_every_queue_channel_the_preload_manifest_has_and_nothing_else() {
    let in_manifest: HashSet<String> = manifest_entries()
        .into_iter()
        .filter(|(kind, channel, _)| kind == "invoke" && channel.starts_with("queue:"))
        .map(|(_, channel, _)| channel)
        .collect();
    let declared: HashSet<String> = QUEUE_COMMANDS.iter().map(|(_, channel)| channel.to_string()).collect();
    assert_eq!(declared, in_manifest);
    assert_eq!(QUEUE_COMMANDS.len(), 12);
}

#[test]
fn names_each_command_as_the_snake_case_of_its_channel() {
    let manifest = manifest_entries();
    for (command, channel) in QUEUE_COMMANDS {
        assert_eq!(*command, channel.replace([':', '-'], "_"), "{channel}");
        let entry = manifest.iter().find(|(_, listed, _)| listed == channel).unwrap_or_else(|| panic!("{channel} is not in the manifest"));
        assert_eq!(entry.2.as_deref(), Some(*command));
    }
}

#[test]
fn declares_the_two_events_the_renderer_listens_to_for_the_queue() {
    assert_eq!(QUEUE_EVENTS, &["queue:updated", "transfer:progress"]);
    let entries = manifest_entries();
    for event in QUEUE_EVENTS {
        assert!(entries.iter().any(|(kind, channel, _)| kind == "on" && channel == event), "{event} is not a subscription in the manifest");
    }
}

#[test]
fn answers_not_ported_from_a_stub_until_the_command_is_ported() {
    for (command, _channel) in QUEUE_COMMANDS {
        let error = queue_command_stub(command);
        assert_eq!(error.code, "NOT_PORTED");
        assert!(error.message.contains(command));
    }
}

#[test]
fn already_serves_the_whole_activity_domain() {
    let commands: Vec<String> = manifest_entries()
        .into_iter()
        .filter(|(kind, channel, _)| kind == "invoke" && channel.starts_with("activity:"))
        .filter_map(|(_, _, command)| command)
        .collect();
    assert!(commands.len() >= 3);
    for command in commands {
        assert!(PORTED.contains(&command.as_str()), "{command} is not ported");
    }
}

#[test]
fn ports_every_queue_command_when_the_engine_lands() {
    for (command, _channel) in QUEUE_COMMANDS {
        assert!(PORTED.contains(command), "{command} is still a NOT_PORTED stub");
    }
}

// ---------------------------------------------------------------------------
// queue:list, queue:stats, queue:reduce-completed
// ---------------------------------------------------------------------------

#[test]
fn lists_every_job_newest_first_as_the_json_the_renderer_reads() {
    let dir = TempDir::new().unwrap();
    let clock = ManualClock::new();
    let queue = queue_in(dir.path(), &clock);
    queue.enqueue("/media/first.mkv", plain_options("conn-1"));
    clock.advance(1_000);
    queue.enqueue("/media/second.mkv", plain_options("conn-1"));

    let listed = queue_list(&queue);

    let names: Vec<&str> = listed.as_array().unwrap().iter().map(|job| job["filename"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["second.mkv", "first.mkv"]);
    assert_eq!(listed[0]["status"], "PENDING");
    assert_eq!(listed[0]["connectionId"], "conn-1");
}

#[test]
fn answers_stats_with_the_lifetime_counter() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Done), ..JobUpdate::default() });

    assert_eq!(queue_stats(&queue), json!({ "lifetimeCompleted": 1 }));
}

#[test]
fn reduces_the_counter_by_a_number_or_a_numeric_string_and_ignores_anything_else() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    for name in ["a", "b", "c", "d"] {
        let id = queue.enqueue(&format!("/media/{name}.mkv"), EnqueueOptions::default());
        queue.update_job(&id, JobUpdate { status: Some(JobStatus::Done), ..JobUpdate::default() });
    }

    let by_number = queue_reduce_completed(&queue, &[json!(1)]);
    assert_eq!(by_number.reply, json!({ "lifetimeCompleted": 3 }));
    assert_eq!(by_number.updates, vec![json!({ "type": "stats" })]);
    assert_eq!(queue_reduce_completed(&queue, &[json!("2")]).reply, json!({ "lifetimeCompleted": 1 }));
    assert_eq!(queue_reduce_completed(&queue, &[json!("many")]).reply, json!({ "lifetimeCompleted": 1 }));
    assert_eq!(queue_reduce_completed(&queue, &[]).reply, json!({ "lifetimeCompleted": 1 }));
}

// ---------------------------------------------------------------------------
// retry, remove, clear
// ---------------------------------------------------------------------------

#[test]
fn retries_a_job_replies_null_and_pushes_a_retry_update() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Error), error_msg: Some("boom".into()), ..JobUpdate::default() });

    let outcome = queue_retry(&queue, &[json!(id)]);

    assert_eq!(outcome.reply, Value::Null);
    assert_eq!(outcome.updates, vec![json!({ "type": "retry", "jobId": id })]);
    assert_eq!(queue.list_jobs()[0].status, JobStatus::Pending);
}

#[test]
fn removes_an_error_job_and_pushes_a_removed_update_even_when_nothing_was_removed() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let failed = queue.enqueue("/media/failed.mkv", EnqueueOptions::default());
    let waiting = queue.enqueue("/media/waiting.mkv", EnqueueOptions::default());
    queue.update_job(&failed, JobUpdate { status: Some(JobStatus::Error), ..JobUpdate::default() });

    let removed = queue_remove(&queue, &[json!(failed)]);
    let untouched = queue_remove(&queue, &[json!(waiting)]);

    assert_eq!((removed.reply, removed.updates), (Value::Null, vec![json!({ "type": "removed", "jobId": failed })]));
    assert_eq!(untouched.updates, vec![json!({ "type": "removed", "jobId": waiting })]);
    assert_eq!(queue.list_jobs().len(), 1);
}

#[test]
fn clears_the_done_jobs_replies_null_and_pushes_a_cleared_update() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let id = queue.enqueue("/media/a.mkv", EnqueueOptions::default());
    queue.update_job(&id, JobUpdate { status: Some(JobStatus::Done), ..JobUpdate::default() });

    let outcome = queue_clear_done(&queue);

    assert_eq!((outcome.reply, outcome.updates), (Value::Null, vec![json!({ "type": "cleared" })]));
    assert!(queue.list_jobs().is_empty());
}

#[test]
fn clears_stale_jobs_replies_with_the_count_and_pushes_one_removed_update_each() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let gone = queue.enqueue("/media/gone.mkv", EnqueueOptions::default());
    queue.enqueue("/media/here.mkv", EnqueueOptions::default());

    let outcome = queue_clear_stale(&queue, &|path| path.ends_with("here.mkv"));

    assert_eq!(outcome.reply, json!({ "removed": 1 }));
    assert_eq!(outcome.updates, vec![json!({ "type": "removed", "jobId": gone })]);
}

// ---------------------------------------------------------------------------
// queue:enqueue-batch
// ---------------------------------------------------------------------------

struct Folder {
    dir: TempDir,
}

impl Folder {
    fn new() -> Folder {
        Folder { dir: TempDir::new().unwrap() }
    }

    fn file(&self, relative: &str, bytes: usize) -> PathBuf {
        let path = self.dir.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![b'x'; bytes]).unwrap();
        path
    }

    fn text(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }
}

fn connection(folder: &Folder, extra: Value) -> Value {
    let mut record = json!({ "id": "conn-1", "type": "sftp", "name": "NAS", "localFolder": folder.text(), "operation": "move" });
    for (key, value) in extra.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

fn batch(queue: &JobQueue, connections: &[Value], connection_id: Value, folder: &Folder, rels: Value) -> winraid_lib::transfer::commands::CommandOutcome {
    queue_enqueue_batch(queue, connections, &[connection_id, json!(folder.text()), rels])
}

#[test]
fn rejects_an_enqueue_batch_with_a_bad_connection_id_an_unknown_connection_or_bad_rel_paths() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    let connections = [connection(&folder, json!({}))];

    for bad_id in [json!(""), json!("   "), json!(7), Value::Null] {
        assert_eq!(batch(&queue, &connections, bad_id, &folder, json!([])).reply, json!({ "ok": false, "error": "Invalid connectionId" }));
    }
    assert_eq!(batch(&queue, &connections, json!("other"), &folder, json!([])).reply, json!({ "ok": false, "error": "connection not found" }));
    assert_eq!(batch(&queue, &connections, json!("conn-1"), &folder, json!("a.mkv")).reply, json!({ "ok": false, "error": "invalid relPaths" }));
    assert!(queue.list_jobs().is_empty());
}

#[test]
fn queues_each_rel_path_in_order_with_the_connections_operation_and_the_file_size() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    let first = folder.file("show/a.mkv", 10);
    folder.file("b.mkv", 20);
    let connections = [connection(&folder, json!({}))];

    let outcome = batch(&queue, &connections, json!("conn-1"), &folder, json!(["show/a.mkv", "b.mkv"]));

    assert_eq!(outcome.reply, json!({ "ok": true, "count": 2 }));
    let jobs = queue.list_jobs();
    assert_eq!(jobs.len(), 2);
    let a = jobs.iter().find(|job| job.rel_path == "show/a.mkv").unwrap();
    assert_eq!((a.operation.as_str(), a.size, a.connection_id.as_deref()), ("move", Some(10), Some("conn-1")));
    assert_eq!(Path::new(&a.src_path), first.as_path());
    assert_eq!(outcome.updates.len(), 2);
    assert!(outcome.updates.iter().all(|update| update["type"] == "added" && update["jobId"].is_string()));
}

#[test]
fn queues_the_base_name_for_a_flat_connection() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    folder.file("show/a.mkv", 10);
    let connections = [connection(&folder, json!({ "folderMode": "flat" }))];

    batch(&queue, &connections, json!("conn-1"), &folder, json!(["show/a.mkv"]));

    assert_eq!(queue.list_jobs()[0].rel_path, "a.mkv");
}

#[test]
fn skips_entries_that_are_not_strings_climb_out_of_the_folder_or_are_blocked_but_still_counts_them() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    folder.file("ok.mkv", 1);
    folder.file("blocked.tmp", 1);
    let connections = [connection(&folder, json!({ "ignoredExtensions": [".tmp"] }))];

    let outcome = batch(&queue, &connections, json!("conn-1"), &folder, json!(["ok.mkv", 5, "../escape.mkv", "a/../../escape.mkv", "blocked.tmp"]));

    assert_eq!(outcome.reply, json!({ "ok": true, "count": 5 }));
    let queued: Vec<String> = queue.list_jobs().into_iter().map(|job| job.rel_path).collect();
    assert_eq!(queued, vec!["ok.mkv"]);
}

// ---------------------------------------------------------------------------
// queue:drop-upload
// ---------------------------------------------------------------------------

fn drop_upload(queue: &JobQueue, connections: &[Value], connection_id: Value, remote_dest: Value, paths: Value) -> winraid_lib::transfer::commands::CommandOutcome {
    queue_drop_upload(queue, connections, &[connection_id, remote_dest, paths])
}

#[test]
fn rejects_a_drop_with_bad_arguments_in_the_documented_order() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    let connections = [connection(&folder, json!({}))];

    assert_eq!(drop_upload(&queue, &connections, json!(""), json!("/in"), json!(["x"])).reply, json!({ "ok": false, "error": "Invalid connectionId" }));
    assert_eq!(drop_upload(&queue, &connections, json!("conn-1"), json!("relative"), json!(["x"])).reply, json!({ "ok": false, "error": "Invalid remoteDest" }));
    assert_eq!(drop_upload(&queue, &connections, json!("conn-1"), json!("/a/../b"), json!(["x"])).reply, json!({ "ok": false, "error": "Invalid remoteDest" }));
    assert_eq!(drop_upload(&queue, &connections, json!("conn-1"), json!("/in"), json!([])).reply, json!({ "ok": false, "error": "Invalid localPaths" }));
    assert_eq!(drop_upload(&queue, &connections, json!("conn-1"), json!("/in"), json!("x")).reply, json!({ "ok": false, "error": "Invalid localPaths" }));
    assert_eq!(drop_upload(&queue, &connections, json!("gone"), json!("/in"), json!(["x"])).reply, json!({ "ok": false, "error": "Connection not found" }));
    assert!(queue.list_jobs().is_empty());
}

#[test]
fn queues_a_dropped_file_as_one_job_with_its_base_name_and_the_drop_destination() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    let file = folder.file("movie.mkv", 7);
    let connections = [connection(&folder, json!({}))];

    let outcome = drop_upload(&queue, &connections, json!("conn-1"), json!("/media/inbox"), json!([file.to_string_lossy()]));

    assert_eq!(outcome.reply, json!({ "ok": true, "count": 1 }));
    let job = &queue.list_jobs()[0];
    assert_eq!((job.rel_path.as_str(), job.remote_dest.as_deref(), job.size, job.operation.as_str()), ("movie.mkv", Some("/media/inbox"), Some(7), "move"));
    assert_eq!(outcome.updates.len(), 1);
}

#[test]
fn queues_a_dropped_folder_as_one_job_per_file_under_the_folder_name() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    folder.file("Photos/a.jpg", 1);
    folder.file("Photos/2026/b.jpg", 2);
    let connections = [connection(&folder, json!({}))];

    let outcome = drop_upload(&queue, &connections, json!("conn-1"), json!("/media/inbox"), json!([folder.dir.path().join("Photos").to_string_lossy()]));

    assert_eq!(outcome.reply, json!({ "ok": true, "count": 2 }));
    let mut rels: Vec<String> = queue.list_jobs().into_iter().map(|job| job.rel_path).collect();
    rels.sort();
    assert_eq!(rels, vec!["Photos/2026/b.jpg", "Photos/a.jpg"]);
}

#[test]
fn skips_dropped_entries_that_are_not_strings_do_not_exist_or_are_blocked() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let folder = Folder::new();
    let kept = folder.file("keep.mkv", 1);
    let blocked = folder.file("skip.tmp", 1);
    let connections = [connection(&folder, json!({ "ignoredExtensions": [".tmp"] }))];

    let outcome = drop_upload(
        &queue,
        &connections,
        json!("conn-1"),
        json!("/in"),
        json!([kept.to_string_lossy(), 4, folder.dir.path().join("missing.mkv").to_string_lossy(), blocked.to_string_lossy()]),
    );

    assert_eq!(outcome.reply, json!({ "ok": true, "count": 1 }));
}

// ---------------------------------------------------------------------------
// the watcher hand-off
// ---------------------------------------------------------------------------

struct SinkRig {
    sink: EngineSink,
    queue: Arc<JobQueue>,
    announced: Arc<Mutex<Vec<String>>>,
    engine_starts: Arc<Mutex<usize>>,
    logs: Arc<Mutex<Vec<String>>>,
    _dir: TempDir,
}

fn sink_rig(connections: Vec<Value>, sizes: Option<u64>) -> SinkRig {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let announced: Arc<Mutex<Vec<String>>> = Arc::default();
    let engine_starts: Arc<Mutex<usize>> = Arc::default();
    let logs: Arc<Mutex<Vec<String>>> = Arc::default();
    let announce = announced.clone();
    let starts = engine_starts.clone();
    let log_sink = logs.clone();
    let lookup: ConnectionFn = Arc::new(move |id| connections.iter().find(|record| record["id"] == id).cloned());
    let sink = EngineSink::new(
        queue.clone(),
        lookup,
        SinkHooks {
            announce_added: Arc::new(move |job_id| announce.lock().unwrap().push(job_id.to_string())),
            start_engine: Arc::new(move || *starts.lock().unwrap() += 1),
            file_size: Arc::new(move |_path| sizes),
        },
        Arc::new(move |_level, message| log_sink.lock().unwrap().push(message.to_string())),
    );
    SinkRig { sink, queue, announced, engine_starts, logs, _dir: dir }
}

fn detected(connection: &str, path: &str, rel: &str, initial: bool) -> FileReady {
    FileReady { connection_id: connection.to_string(), path: PathBuf::from(path), rel_path: rel.to_string(), initial }
}

fn watched_connection() -> Value {
    json!({ "id": "conn-1", "type": "sftp", "name": "NAS", "operation": "move" })
}

#[test]
fn queues_a_detected_file_with_the_connections_operation_and_starts_the_engine() {
    let mut rig = sink_rig(vec![watched_connection()], Some(42));

    rig.sink.file_ready(detected("conn-1", "C:\\watch\\sub\\a.mkv", "sub/a.mkv", false));

    let jobs = rig.queue.list_jobs();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!((job.rel_path.as_str(), job.operation.as_str(), job.size, job.connection_id.as_deref()), ("sub/a.mkv", "move", Some(42), Some("conn-1")));
    assert_eq!(job.src_path, "C:\\watch\\sub\\a.mkv");
    assert_eq!(*rig.announced.lock().unwrap(), vec![job.id.clone()]);
    assert_eq!(*rig.engine_starts.lock().unwrap(), 1);
}

#[test]
fn logs_and_queues_nothing_for_a_file_of_an_unknown_connection() {
    let mut rig = sink_rig(vec![], None);

    rig.sink.file_ready(detected("gone", "C:\\watch\\a.mkv", "a.mkv", false));

    assert!(rig.queue.list_jobs().is_empty());
    assert!(rig.announced.lock().unwrap().is_empty());
    assert_eq!(*rig.engine_starts.lock().unwrap(), 0);
    assert!(rig.logs.lock().unwrap().iter().any(|line| line == "File detected for unknown connection gone \u{2014} skipping"), "{:?}", rig.logs.lock().unwrap());
}

#[test]
fn leaves_a_file_the_queue_already_knows_alone_during_the_initial_scan_only() {
    let mut rig = sink_rig(vec![watched_connection()], Some(1));
    rig.queue.enqueue("C:\\watch\\a.mkv", plain_options("conn-1"));

    rig.sink.file_ready(detected("conn-1", "C:\\watch\\a.mkv", "a.mkv", true));
    assert_eq!(rig.queue.list_jobs().len(), 1, "a scanned file that is already queued is not queued twice");
    assert_eq!(*rig.engine_starts.lock().unwrap(), 0);

    rig.sink.file_ready(detected("conn-1", "C:\\watch\\a.mkv", "a.mkv", false));
    assert_eq!(rig.queue.list_jobs().len(), 2, "a live event queues it");
}

#[test]
fn reports_a_queued_running_done_or_cleared_file_as_already_transferred_but_not_a_failed_one() {
    let dir = TempDir::new().unwrap();
    let queue = queue_in(dir.path(), &ManualClock::new());
    let check = already_transferred(queue.clone());
    let pending = queue.enqueue("/watch/pending.mkv", plain_options("conn-1"));
    let done = queue.enqueue("/watch/done.mkv", plain_options("conn-1"));
    let failed = queue.enqueue("/watch/failed.mkv", plain_options("conn-1"));
    queue.update_job(&done, JobUpdate { status: Some(JobStatus::Done), ..JobUpdate::default() });
    queue.update_job(&failed, JobUpdate { status: Some(JobStatus::Error), ..JobUpdate::default() });
    let cleared = queue.enqueue("/watch/cleared.mkv", plain_options("conn-1"));
    queue.update_job(&cleared, JobUpdate { status: Some(JobStatus::Done), ..JobUpdate::default() });
    queue.clear_done();
    let _ = pending;

    assert!(check("conn-1", Path::new("/watch/pending.mkv")));
    assert!(check("conn-1", Path::new("/watch/cleared.mkv")));
    assert!(!check("conn-1", Path::new("/watch/failed.mkv")));
    assert!(!check("conn-1", Path::new("/watch/unknown.mkv")));
    assert!(!check("conn-2", Path::new("/watch/pending.mkv")), "another connection's file is a different file");
}
