//! The transfer engine (`electron/transfer/engine.js`): drains the queue,
//! running up to `transferConcurrency` jobs at once through the backends, and
//! reports what happened as events. It owns scheduling, retry and backoff,
//! the delete-local follow-up and cancellation, and knows nothing about
//! Tauri: everything it touches is injected.
//!
//! # Rules
//!
//! The numbered rules below are the engine's contract; `tests/transfer_contract.rs`
//! asserts each of them (same scenarios as the JS contract suite). They hold
//! for any implementation of the engine.
//!
//! ## Queue and scheduling
//!
//! - R1 Jobs start oldest first; a job that fails does not block the next.
//! - R2 Nothing is dequeued before start, after stop, or while paused. Pause
//!   and stop never abort the transfers already running; they finish.
//!   Starting twice is the same as starting once.
//! - R3 A job moves PENDING -> TRANSFERRING -> DONE (progress 1) or ERROR
//!   (`errorMsg` set). Progress is reported while it runs; the renderer feed
//!   is throttled but the final tick (100%) is always sent.
//! - R4 A job whose connection was deleted fails `Connection not found or
//!   deleted.`; an unknown connection type fails `Backend init failed: ...`.
//!
//! ## Where and how a file lands
//!
//! - R5 Remote path = (`job.remoteDest` or the connection's remote root) +
//!   relPath.
//! - R6 Missing remote directories are created, parents first (mkdir -p);
//!   existing ones are not recreated.
//! - R7 The source's atime/mtime are copied to the remote file (whole
//!   seconds). A failure to set them is only logged; the job is still DONE.
//! - R8 The SFTP link is opened with a 10 s ready timeout and without
//!   recording host keys (a transfer never writes config); keepalives go out
//!   every 10 s and the link is dropped after 3 missed.
//!
//! ## Same name already on the remote
//!
//! - R9 Copy connections: a remote file of the SAME SIZE counts as already
//!   transferred -> "skipped", job DONE, nothing uploaded, no "complete"
//!   notification, no activity entry. A different size is overwritten.
//! - R10 Delete-local connections (operation `move`, or folderMode
//!   `mirror_clean`): a fresh job never skips past or overwrites a remote
//!   file it did not write. With `renameDuplicates` it lands as `name (n).ext`
//!   (first free n) and reports that name; without, it is a "conflict": job
//!   ERROR `Already exists on remote — local file kept`, a failure
//!   notification and activity entry, nothing uploaded, local file kept. A
//!   conflict is final (not retried by itself).
//! - R11 The path a job resolved to (`targetRelPath`) is stored before the
//!   first byte is written. A job that already has one resumes there:
//!   whatever is at that path is its own partial upload (never a conflict,
//!   never renamed again); same size -> skip, otherwise upload again from
//!   byte 0.
//!
//! ## The local source
//!
//! - R12 Delete-local connections remove the source (Recycle Bin first, an
//!   outright delete if the bin refuses) only after the upload completed.
//!   Never after a failure, a network requeue or a conflict. A skip deletes it
//!   only on a `move` connection whose job resumes its own upload
//!   (`targetRelPath` set): the remote copy is then the job's, finished
//!   before the app went down. mirror_clean keeps it on a skip (R13).
//! - R13 mirror_clean also removes emptied parent folders up to, never
//!   including, the watched root, unless `keepEmptyDirs`; only after a real
//!   transfer (not a skip). Folders that still hold anything stay.
//! - R14 A job cancelled while it was uploading is aborted within a second
//!   and is not overwritten with DONE: it stays ERROR `Cancelled`, the local
//!   source is kept even on a delete-local connection, no completion
//!   notification, and a network error from the aborted upload never puts it
//!   back to PENDING. The queue moves on to the next job. Cancelling a
//!   PENDING job removes it.
//!
//! ## Failure handling
//!
//! - R15 Network errors do not fail a job; it goes back to PENDING
//!   (progress 0) and every job of that configured connection waits: 5 s,
//!   doubling per consecutive failure, up to 60 s. Other connections' jobs go
//!   on. What counts as a network error: [`super::errors::is_network_error`].
//! - R16 A completed transfer (including a skip) resets that connection's
//!   backoff.
//! - R17 `interrupt()` (the PC woke from sleep): resets the backoff; if a
//!   transfer is running it is aborted and requeued without any wait and
//!   retried at once. Idle, it only resets the backoff.
//! - R18 Any other error fails the job (ERROR, no backoff, queue goes on,
//!   local file kept, failure notification + activity entry) with the short
//!   message of [`super::errors::friendly_error`].
//! - R19 After a mid-transfer disconnect the partial remote file is replaced
//!   by the retry (size differs), at the same path (R11).
//!
//! ## Restart
//!
//! - R20 The queue survives the app quitting; a job that was TRANSFERRING
//!   comes back PENDING and is transferred again; DONE jobs are not repeated.
//!
//! ## The SSH connection
//!
//! - R21 Each configured connection has at most one SSH connection, opened
//!   on its first job and reused by every job after it; two configured
//!   connections never share one.
//! - R22 It is closed after 30 s with no job (measured on the engine's clock,
//!   which the poll checks), and on `stop()` or quit. The next job opens a new
//!   one.
//! - R23 A connection that errors or that the server closes is never reused:
//!   the job it was carrying is requeued (R15) and the retry opens a fresh
//!   connection, even when the close reaches no pending request (a reply that
//!   never comes must not hang the queue). A connection closed while idle is
//!   replaced on the next job without failing or requeueing it.
//! - R24 An authentication failure makes one connection attempt and fails
//!   every PENDING job of that configured connection with `Authentication
//!   failed` (a wrong password must not be tried once per file: the NAS may
//!   ban the address). Other connections' jobs are unaffected; a job queued
//!   afterwards tries again.
//! - R25 The queue drains back to back: when a job ends or one is enqueued
//!   the next starts at once, with no poll gap.
//! - R26 Up to N jobs run at once (`transferConcurrency`, default 4, clamped
//!   to 1..8, read each time a slot frees), sharing the connection; each
//!   reports its own progress. Two jobs that land on the same remote path
//!   never run at once. Cancelling one leaves the others running.
//!
//! ## Kept as is (questionable)
//!
//! - Q3 ECONNREFUSED is a network error: a refused connection never fails a
//!   job, it is retried forever with backoff.
//! - Q5 Same-size is the only integrity check: a different file of equal size
//!   counts as already transferred on a copy connection.
//!
//! # Time and tasks
//!
//! The engine reads [`Clock::now_ms`] for every deadline and starts no timer:
//! the host calls [`Engine::poll`] every [`POLL_INTERVAL_MS`] (the fallback
//! that notices a backoff running out and closes idle connections). Jobs run
//! as tokio tasks spawned on the runtime the engine methods are called from.
//! A job starts the moment a slot frees or one is queued (the drain is
//! scheduled on the runtime, not run inline, so a caller that queues a job and
//! then updates it in the same breath finishes before it starts).

use std::sync::Arc;

use serde_json::Value;

use super::backend::BackendFactory;
use super::feed::ProgressTick;
use super::local_delete::LocalTrash;
use super::queue::QueueStore;
use super::queue_data::Job;
use super::{Clock, LogFn};

/// How often the host calls [`Engine::poll`].
pub const POLL_INTERVAL_MS: i64 = 800;
/// The wait after the first network failure of a connection; it doubles per
/// consecutive failure.
pub const RETRY_BASE_MS: i64 = 5_000;
/// The longest wait after network failures.
pub const RETRY_MAX_MS: i64 = 60_000;
/// Progress events of one job are sent at most this often (the final one
/// always is).
pub const PROGRESS_THROTTLE_MS: i64 = 100;

/// What the engine reports. Every payload that carries a job holds the job as
/// the renderer shows it after the change.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    /// The job went TRANSFERRING (progress 0).
    Started { job: Job },
    /// Progress of a running job; throttled, with the final tick always sent.
    Progress(ProgressTick),
    /// DONE after a real transfer; `landed_name` is the name it landed under.
    Done { job: Job, landed_name: String },
    /// DONE because the remote already held a same-size copy.
    Skipped { job: Job },
    /// ERROR because a delete-local connection met a file it did not write.
    Conflict { job: Job, message: String },
    /// ERROR with the short message.
    Failed { job: Job, message: String },
    /// Network failure: back to PENDING (progress 0).
    Requeued { job: Job },
    /// A PENDING job the user cancelled left the queue.
    CancelledRemoved { job_id: String },
    /// A running job was marked ERROR `Cancelled`.
    CancelledRunning { job_id: String, job: Job },
    /// A cancelled job's transfer then ended (finished or failed); `job` is
    /// the store's current state of it.
    CancelledAfterTransfer { job_id: String, job: Job },
}

/// What [`Engine::cancel`] answers: `{ ok: true }`, or `{ ok: false, error:
/// "job not found" }`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CancelReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub type EventListener = Arc<dyn Fn(&EngineEvent) + Send + Sync>;

/// Reads a connection record (config JSON) by id.
pub type ConnectionLookup = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

/// Raises a desktop notification `(title, body)`.
pub type NotifyFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Everything the engine touches.
pub struct EngineDeps<Factory: BackendFactory> {
    pub queue: Arc<dyn QueueStore>,
    pub factory: Arc<Factory>,
    pub clock: Arc<dyn Clock>,
    /// The connection record (config JSON) with this id, read fresh each time.
    pub get_connection: ConnectionLookup,
    /// The `transferConcurrency` setting, read each time a slot frees (see
    /// [`super::concurrency::concurrency_setting`]).
    pub get_concurrency: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    /// A desktop notification `(title, body)`.
    pub notify: NotifyFn,
    /// Pushes an Activity entry.
    pub activity: Arc<dyn Fn(Value) + Send + Sync>,
    pub log: LogFn,
    pub trash: Arc<dyn LocalTrash>,
}

pub struct Engine<Factory: BackendFactory> {
    deps: EngineDeps<Factory>,
}

impl<Factory: BackendFactory> Engine<Factory> {
    pub fn new(deps: EngineDeps<Factory>) -> Arc<Engine<Factory>> {
        Arc::new(Engine { deps })
    }

    /// Registers a listener for every event; the returned function removes
    /// it. Listeners run synchronously, in registration order.
    pub fn subscribe(&self, _listener: EventListener) -> Box<dyn FnOnce() + Send> {
        let _ = &self.deps;
        todo!("Engine::subscribe")
    }

    /// Idempotent: starts draining the queue if it is not already, listens
    /// for newly pending jobs and wakes a drain. Logs `Transfer worker started.`
    pub fn start(self: &Arc<Self>) {
        todo!("Engine::start")
    }

    /// Stops draining and closes the engine's connections. Transfers already
    /// running finish; their connection closes when the last of them does.
    /// Logs `Transfer worker stopped.`
    pub fn stop(&self) {
        todo!("Engine::stop")
    }

    /// True between `start` and `stop`.
    pub fn is_running(&self) -> bool {
        todo!("Engine::is_running")
    }

    /// Prevents starting new jobs; the running ones finish normally.
    pub fn pause(&self) {
        todo!("Engine::pause")
    }

    /// Lifts the pause and wakes a drain.
    pub fn resume(self: &Arc<Self>) {
        todo!("Engine::resume")
    }

    /// Aborts every running transfer (they go back in the queue) and retries
    /// without waiting out any backoff. Used after the PC wakes, when the
    /// connections the transfers were using are gone even if nothing has
    /// noticed yet: every connection, idle ones included, is closed and
    /// reopened on demand.
    pub fn interrupt(self: &Arc<Self>, _reason: &str) {
        todo!("Engine::interrupt")
    }

    /// The user cancelling a queue row. A PENDING job is marked ERROR
    /// `Cancelled`, removed from the queue and reported as
    /// `CancelledRemoved`; a TRANSFERRING one is marked ERROR `Cancelled`,
    /// reported as `CancelledRunning` and its transfer aborted (the bytes
    /// already sent stay on the remote, the local source is kept). A job in
    /// any other state is left alone and still answers `ok`. An unknown id
    /// answers `{ ok: false, error: "job not found" }` and touches nothing.
    pub fn cancel(&self, _job_id: &str) -> CancelReply {
        todo!("Engine::cancel")
    }

    /// The fallback tick: closes the idle connections (logging `Closed <n>
    /// idle transfer connection(s).`) and drains.
    pub fn poll(self: &Arc<Self>) {
        todo!("Engine::poll")
    }
}

/// Calls `tick` every `period` on the current runtime until the handle is
/// dropped or aborted: the app's poll loop (the engine's [`Engine::poll`]
/// every [`POLL_INTERVAL_MS`], the queue's `persist_due` and the feed's
/// `flush_due` every 50 ms).
pub fn spawn_ticker(
    _period: std::time::Duration,
    _tick: impl Fn() + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    todo!("spawn_ticker")
}
