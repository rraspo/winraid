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

use serde_json::Value;

use crate::commands::{not_ported, CommandError};

use super::queue::JobQueue;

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

/// `queue:list`: every job, newest first, as a JSON array of the jobs.
pub fn queue_list(_queue: &JobQueue) -> Value {
    todo!("queue_list")
}

/// `queue:stats`: `{ "lifetimeCompleted": n }`.
pub fn queue_stats(_queue: &JobQueue) -> Value {
    todo!("queue_stats")
}

/// `queue:reduce-completed(n)`: lowers the lifetime counter by `Number(n) ||
/// 0` (a string of digits counts, anything else is 0). Replies
/// `{ lifetimeCompleted }`; pushes `{ type: "stats" }`.
pub fn queue_reduce_completed(_queue: &JobQueue, _args: &[Value]) -> CommandOutcome {
    todo!("queue_reduce_completed")
}

/// `queue:retry(jobId)`: retries the job; replies `null`; pushes
/// `{ type: "retry", jobId }`.
pub fn queue_retry(_queue: &JobQueue, _args: &[Value]) -> CommandOutcome {
    todo!("queue_retry")
}

/// `queue:remove(jobId)`: removes an ERROR job; replies `null`; pushes
/// `{ type: "removed", jobId }` (even when nothing was removed).
pub fn queue_remove(_queue: &JobQueue, _args: &[Value]) -> CommandOutcome {
    todo!("queue_remove")
}

/// `queue:clear-done`: clears the DONE jobs; replies `null`; pushes
/// `{ type: "cleared" }`.
pub fn queue_clear_done(_queue: &JobQueue) -> CommandOutcome {
    todo!("queue_clear_done")
}

/// `queue:clear-stale`: removes the PENDING and ERROR jobs whose source file
/// is gone (`exists` answers for a local path); replies `{ removed: n }`;
/// pushes `{ type: "removed", jobId }` per removed job.
pub fn queue_clear_stale(_queue: &JobQueue, _exists: &dyn Fn(&str) -> bool) -> CommandOutcome {
    todo!("queue_clear_stale")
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
pub fn queue_enqueue_batch(_queue: &JobQueue, _connections: &[Value], _args: &[Value]) -> CommandOutcome {
    todo!("queue_enqueue_batch")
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
pub fn queue_drop_upload(_queue: &JobQueue, _connections: &[Value], _args: &[Value]) -> CommandOutcome {
    todo!("queue_drop_upload")
}
