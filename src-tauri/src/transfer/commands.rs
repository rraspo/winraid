//! The `queue:` commands and events the renderer uses, and how the engine
//! answers them (the `queue:*` handlers of `electron/main.js`).
//!
//! Naming and shape follow `src/platform/tauriApi.js`: the command is the
//! snake_case of the IPC channel (`queue:clear-done` is `queue_clear_done`),
//! arguments arrive as `{ args: [...] }`, and the renderer subscribes to
//! events by channel name. Until a command is ported it answers
//! [`not_ported`]; porting one means adding it to
//! [`crate::commands::PORTED`] and to the handler list in `lib.rs`.
//!
//! The `activity:` domain needs nothing here: `activity_tail`,
//! `activity_clear` and `activity_reveal` are already served from
//! [`crate::desktop::activity`] and the `activity:entry` event is emitted by
//! [`crate::shell::record_activity`], which is what the engine's `activity`
//! dependency is wired to.
//!
//! The pure parts of each handler are functions here, taking the queue and
//! the config's connection records, and returning a [`CommandOutcome`]: the
//! reply the renderer gets and the `queue:updated` payloads to send (through
//! [`super::feed::RendererFeed::now`]) after it.
//!
//! Engine passthroughs (no pure part): `queue_cancel` is
//! [`super::engine::Engine::cancel`]'s reply; `queue_pause` and `queue_resume`
//! are `pause()` and `resume()` and reply `null`. `watcher_pause_all` also
//! stops the engine (closing its connections) and `watcher_resume_all` starts
//! it; starting a watcher kicks the engine when any job is PENDING.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::commands::{not_ported, CommandError};
use crate::config::validate_remote_path;
use crate::remote::path_guard::is_within_base;
use crate::watcher::rules::{is_extension_blocked, ExtensionFilter};

use super::queue::{EnqueueOptions, JobQueue, QueueStore};

/// The queue commands: `(command, IPC channel)`, in `preload.js` order.
pub const QUEUE_COMMANDS: &[(&str, &str)] = &[
    ("queue_list", "queue:list"),
    ("queue_stats", "queue:stats"),
    ("queue_reduce_completed", "queue:reduce-completed"),
    ("queue_retry", "queue:retry"),
    ("queue_remove", "queue:remove"),
    ("queue_clear_done", "queue:clear-done"),
    ("queue_clear_stale", "queue:clear-stale"),
    ("queue_enqueue_batch", "queue:enqueue-batch"),
    ("queue_drop_upload", "queue:drop-upload"),
    ("queue_cancel", "queue:cancel"),
    ("queue_pause", "queue:pause"),
    ("queue_resume", "queue:resume"),
];

/// The events the queue pushes: job changes and progress ticks.
pub const QUEUE_EVENTS: &[&str] = &["queue:updated", "transfer:progress"];

/// What every queue command answers until it is ported.
pub fn queue_command_stub(command: &str) -> CommandError {
    not_ported(command)
}

/// A handler's result: the value the renderer gets and the `queue:updated`
/// payloads to push after it.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOutcome {
    pub reply: Value,
    pub updates: Vec<Value>,
}

impl CommandOutcome {
    fn rejected(error: &str) -> CommandOutcome {
        CommandOutcome { reply: json!({ "ok": false, "error": error }), updates: Vec::new() }
    }
}

/// `queue:list`: every job, newest first, as a JSON array of the jobs.
pub fn queue_list(queue: &JobQueue) -> Value {
    serde_json::to_value(queue.list_jobs()).unwrap_or_else(|_| Value::Array(Vec::new()))
}

/// `queue:stats`: `{ "lifetimeCompleted": n }`.
pub fn queue_stats(queue: &JobQueue) -> Value {
    json!({ "lifetimeCompleted": queue.lifetime_completed() })
}

/// `Number(value) || 0`.
fn number_or_zero(value: Option<&Value>) -> f64 {
    let number = match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    };
    if number.is_finite() {
        number
    } else {
        0.0
    }
}

fn first_text(args: &[Value]) -> String {
    args.first().and_then(Value::as_str).unwrap_or_default().to_string()
}

/// `queue:reduce-completed(n)`: lowers the lifetime counter by `Number(n) ||
/// 0` (a string of digits counts, anything else is 0). Replies
/// `{ lifetimeCompleted }`; pushes `{ type: "stats" }`.
pub fn queue_reduce_completed(queue: &JobQueue, args: &[Value]) -> CommandOutcome {
    let lifetime_completed = queue.reduce_lifetime_completed(number_or_zero(args.first()));
    CommandOutcome { reply: json!({ "lifetimeCompleted": lifetime_completed }), updates: vec![json!({ "type": "stats" })] }
}

/// `queue:retry(jobId)`: retries the job; replies `null`; pushes
/// `{ type: "retry", jobId }`.
pub fn queue_retry(queue: &JobQueue, args: &[Value]) -> CommandOutcome {
    let job_id = first_text(args);
    queue.retry_job(&job_id);
    CommandOutcome { reply: Value::Null, updates: vec![json!({ "type": "retry", "jobId": job_id })] }
}

/// `queue:remove(jobId)`: removes an ERROR job; replies `null`; pushes
/// `{ type: "removed", jobId }` (even when nothing was removed).
pub fn queue_remove(queue: &JobQueue, args: &[Value]) -> CommandOutcome {
    let job_id = first_text(args);
    queue.remove_job(&job_id);
    CommandOutcome { reply: Value::Null, updates: vec![json!({ "type": "removed", "jobId": job_id })] }
}

/// `queue:clear-done`: clears the DONE jobs; replies `null`; pushes
/// `{ type: "cleared" }`.
pub fn queue_clear_done(queue: &JobQueue) -> CommandOutcome {
    queue.clear_done();
    CommandOutcome { reply: Value::Null, updates: vec![json!({ "type": "cleared" })] }
}

/// `queue:clear-stale`: removes the PENDING and ERROR jobs whose source file
/// is gone (`exists` answers for a local path); replies `{ removed: n }`;
/// pushes `{ type: "removed", jobId }` per removed job.
pub fn queue_clear_stale(queue: &JobQueue, exists: &dyn Fn(&str) -> bool) -> CommandOutcome {
    let removed = queue.clear_stale(exists);
    CommandOutcome {
        reply: json!({ "removed": removed.len() }),
        updates: removed.iter().map(|job_id| json!({ "type": "removed", "jobId": job_id })).collect(),
    }
}

/// A connection id argument: a non-blank string.
fn connection_id_of(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|text| !text.trim().is_empty()).map(str::to_string)
}

fn find_connection<'a>(connections: &'a [Value], connection_id: &str) -> Option<&'a Value> {
    connections.iter().find(|record| record.get("id").and_then(Value::as_str) == Some(connection_id))
}

fn file_size(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|metadata| metadata.len())
}

fn base_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn operation_of(connection: &Value) -> Option<String> {
    connection.get("operation").and_then(Value::as_str).map(str::to_string)
}

/// `queue:enqueue-batch(connectionId, localFolder, relPaths)`.
///
/// Replies, checked in this order: `{ ok: false, error: "Invalid
/// connectionId" }` (not a non-blank string), `{ ok: false, error:
/// "connection not found" }`, `{ ok: false, error: "invalid relPaths" }` (not
/// an array). Otherwise each rel path is queued, in order, as
/// `localFolder/rel` with the connection's `operation`, the file's size (null
/// when it cannot be read) and `connectionId`; the job's `relPath` is the base
/// name for a `flat` connection, else the rel path itself. Skipped without
/// a reply: an entry that is not a string or contains `..`, a file outside
/// the connection's local folder, and a file the connection's extension
/// filters block. Pushes `{ type: "added", jobId }` per job and replies
/// `{ ok: true, count }` where `count` is the number of rel paths received
/// (skipped ones included).
pub fn queue_enqueue_batch(queue: &JobQueue, connections: &[Value], args: &[Value]) -> CommandOutcome {
    let Some(connection_id) = connection_id_of(args.first()) else {
        return CommandOutcome::rejected("Invalid connectionId");
    };
    let Some(connection) = find_connection(connections, &connection_id) else {
        return CommandOutcome::rejected("connection not found");
    };
    let Some(rel_paths) = args.get(2).and_then(Value::as_array) else {
        return CommandOutcome::rejected("invalid relPaths");
    };
    let local_folder = args.get(1).and_then(Value::as_str).unwrap_or_default();
    let watch_root = connection.get("localFolder").and_then(Value::as_str).unwrap_or_default();
    let filter = ExtensionFilter::from_connection(connection);
    let flat = connection.get("folderMode").and_then(Value::as_str) == Some("flat");

    let mut updates = Vec::new();
    for entry in rel_paths {
        let Some(rel) = entry.as_str().filter(|rel| !rel.contains("..")) else { continue };
        let mut file_path = PathBuf::from(local_folder);
        file_path.extend(rel.split('/'));
        if !is_within_base(Path::new(watch_root), &file_path) || is_extension_blocked(&file_path, &filter) {
            continue;
        }
        let rel_path = if flat { base_name(&file_path) } else { rel.to_string() };
        let job_id = queue.enqueue(
            &file_path.to_string_lossy(),
            EnqueueOptions {
                rel_path: Some(rel_path),
                operation: operation_of(connection),
                connection_id: Some(connection_id.clone()),
                size: file_size(&file_path),
                remote_dest: None,
            },
        );
        updates.push(json!({ "type": "added", "jobId": job_id }));
    }
    CommandOutcome { reply: json!({ "ok": true, "count": rel_paths.len() }), updates }
}

/// Every file under `directory`, recursively, as `(full path, rel path)` with
/// the rel path prefixed by `prefix`.
fn collect_files(directory: &Path, prefix: &str, found: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(directory) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{prefix}/{name}");
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            collect_files(&entry.path(), &rel, found);
        } else if kind.is_file() {
            found.push((entry.path(), rel));
        }
    }
}

/// `queue:drop-upload(connectionId, remoteDest, localPaths)`.
///
/// Replies, checked in this order: `{ ok: false, error: "Invalid
/// connectionId" }`, `{ ok: false, error: "Invalid remoteDest" }` (refused by
/// [`crate::config::validate_remote_path`]), `{ ok: false, error: "Invalid
/// localPaths" }` (not a non-empty array), `{ ok: false, error: "Connection
/// not found" }`. Otherwise each local path that exists is queued: a file as
/// one job with `relPath` its base name, a folder as one job per file in it
/// (recursively) with `relPath` `<folder name>/<path below it>`; every job
/// carries `remoteDest`, the connection's `operation`, the size and
/// `connectionId`. Entries that are not strings, do not exist, or are blocked
/// by the extension filters are skipped. Pushes `{ type: "added", jobId }` per
/// job and replies `{ ok: true, count }` with the number of jobs queued.
pub fn queue_drop_upload(queue: &JobQueue, connections: &[Value], args: &[Value]) -> CommandOutcome {
    let Some(connection_id) = connection_id_of(args.first()) else {
        return CommandOutcome::rejected("Invalid connectionId");
    };
    let remote_dest = args.get(1).cloned().unwrap_or(Value::Null);
    if !validate_remote_path(&remote_dest) {
        return CommandOutcome::rejected("Invalid remoteDest");
    }
    let Some(local_paths) = args.get(2).and_then(Value::as_array).filter(|paths| !paths.is_empty()) else {
        return CommandOutcome::rejected("Invalid localPaths");
    };
    let Some(connection) = find_connection(connections, &connection_id) else {
        return CommandOutcome::rejected("Connection not found");
    };
    let remote_dest = remote_dest.as_str().unwrap_or_default().to_string();
    let filter = ExtensionFilter::from_connection(connection);

    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    for entry in local_paths {
        let Some(text) = entry.as_str() else { continue };
        let path = PathBuf::from(text);
        let Ok(metadata) = fs::metadata(&path) else { continue };
        if metadata.is_file() {
            let name = base_name(&path);
            candidates.push((path, name));
        } else if metadata.is_dir() {
            collect_files(&path, &base_name(&path), &mut candidates);
        }
    }

    let mut updates = Vec::new();
    for (path, rel_path) in candidates {
        if is_extension_blocked(&path, &filter) {
            continue;
        }
        let job_id = queue.enqueue(
            &path.to_string_lossy(),
            EnqueueOptions {
                rel_path: Some(rel_path),
                operation: operation_of(connection),
                connection_id: Some(connection_id.clone()),
                size: file_size(&path),
                remote_dest: Some(remote_dest.clone()),
            },
        );
        updates.push(json!({ "type": "added", "jobId": job_id }));
    }
    CommandOutcome { reply: json!({ "ok": true, "count": updates.len() }), updates }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_like_javascript_number_or_zero() {
        assert_eq!(number_or_zero(Some(&json!(3))), 3.0);
        assert_eq!(number_or_zero(Some(&json!(" 2 "))), 2.0);
        assert_eq!(number_or_zero(Some(&json!("many"))), 0.0);
        assert_eq!(number_or_zero(Some(&json!(true))), 1.0);
        assert_eq!(number_or_zero(Some(&Value::Null)), 0.0);
        assert_eq!(number_or_zero(None), 0.0);
        assert_eq!(number_or_zero(Some(&json!("Infinity"))), 0.0);
    }
}
