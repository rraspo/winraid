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

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

use crate::desktop::logger::LogLevel;
use crate::watcher::folder_mode::{deletes_local_after_upload, should_prune_empty_dirs, FolderModeSettings};

use super::activity::{collapse_slashes, remote_targets, upload_failure_entry, upload_success_entry};
use super::backend::{AbortSignal, Backend, BackendFactory, TransferOptions, TransferOutcome};
use super::concurrency::transfer_concurrency;
use super::errors::{friendly_error, is_network_error, TransferError, AUTH_FAILED};
use super::feed::ProgressTick;
use super::local_delete::{delete_local_file, LocalDelete, LocalTrash};
use super::notifications::BatchOutcome;
use super::queue::{JobUpdate, QueueStore};
use super::queue_data::{Job, JobStatus};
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

/// What a configured connection's network failures have cost it: jobs of it
/// wait until `retry_at`. `outage` counts the failures that set a wait: a job
/// started before the latest one carried the same outage down with it and
/// does not count again, so N workers losing one link wait 5 s, not
/// 5 s * 2^(N-1).
#[derive(Default)]
struct Backoff {
    failures: u32,
    retry_at: i64,
    outage: u64,
}

/// A job running now.
struct Slot {
    job_id: String,
    connection_id: Option<String>,
    signal: AbortSignal,
    /// The remote files it may write (see [`remote_targets`]); a resolved
    /// duplicate name is added once the backend commits it.
    targets: Mutex<Vec<String>>,
    /// The connection's `outage` when the job started.
    outage: u64,
    /// A rejected login of this connection was already reported.
    login_reported: AtomicBool,
}

#[derive(Default)]
struct State {
    /// Between `start` and `stop`.
    started: bool,
    /// No new job starts; the running ones finish.
    paused: bool,
    drain_scheduled: bool,
    running: Vec<Arc<Slot>>,
    backoff: HashMap<String, Backoff>,
    /// What finished since the engine was last idle, for one desktop
    /// notification per batch instead of a toast per file.
    outcome: BatchOutcome,
    /// Stops listening for newly pending jobs.
    unsubscribe: Option<Box<dyn FnOnce() + Send>>,
}

fn backoff_key(connection_id: Option<&str>) -> String {
    connection_id.unwrap_or_default().to_string()
}

/// The first eight characters of an id, for log lines.
fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// JS truthiness of a config value (`!!conn.renameDuplicates`).
fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// Removes a running job's slot when its task ends, however it ends, and
/// starts whatever can run next.
struct SlotGuard<Factory: BackendFactory> {
    engine: Arc<Engine<Factory>>,
    job_id: String,
}

impl<Factory: BackendFactory> Drop for SlotGuard<Factory> {
    fn drop(&mut self) {
        self.engine.lock_state().running.retain(|slot| slot.job_id != self.job_id);
        self.engine.wake();
    }
}

pub struct Engine<Factory: BackendFactory> {
    deps: EngineDeps<Factory>,
    state: Mutex<State>,
    listeners: Arc<Mutex<Vec<(u64, EventListener)>>>,
    next_listener: AtomicU64,
    runtime: tokio::runtime::Handle,
}

impl<Factory: BackendFactory> Engine<Factory> {
    /// Builds the engine on the tokio runtime it is called from: the jobs
    /// run as tasks of that runtime.
    pub fn new(deps: EngineDeps<Factory>) -> Arc<Engine<Factory>> {
        Arc::new(Engine {
            deps,
            state: Mutex::new(State::default()),
            listeners: Arc::default(),
            next_listener: AtomicU64::new(0),
            runtime: tokio::runtime::Handle::current(),
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn log(&self, level: LogLevel, message: &str) {
        (self.deps.log)(level, message);
    }

    fn emit(&self, event: EngineEvent) {
        let listeners: Vec<EventListener> =
            self.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().map(|(_, listener)| listener.clone()).collect();
        for listener in listeners {
            listener(&event);
        }
    }

    /// Registers a listener for every event; the returned function removes
    /// it. Listeners run synchronously, in registration order.
    pub fn subscribe(&self, listener: EventListener) -> Box<dyn FnOnce() + Send> {
        let id = self.next_listener.fetch_add(1, Ordering::SeqCst);
        self.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((id, listener));
        let listeners = self.listeners.clone();
        Box::new(move || listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(listener_id, _)| *listener_id != id))
    }

    /// Idempotent: starts draining the queue if it is not already, listens
    /// for newly pending jobs and wakes a drain. Logs `Transfer worker started.`
    pub fn start(self: &Arc<Self>) {
        {
            let mut state = self.lock_state();
            if state.started {
                return;
            }
            state.started = true;
            let weak = Arc::downgrade(self);
            state.unsubscribe = Some(self.deps.queue.on_pending(Arc::new(move || {
                if let Some(engine) = weak.upgrade() {
                    engine.wake();
                }
            })));
        }
        self.log(LogLevel::Info, "Transfer worker started.");
        self.wake();
    }

    /// Stops draining and closes the engine's connections. Transfers already
    /// running finish; their connection closes when the last of them does.
    /// Logs `Transfer worker stopped.`
    pub fn stop(&self) {
        let unsubscribe = {
            let mut state = self.lock_state();
            state.started = false;
            state.unsubscribe.take()
        };
        if let Some(unsubscribe) = unsubscribe {
            unsubscribe();
        }
        self.deps.factory.close_all();
        self.log(LogLevel::Info, "Transfer worker stopped.");
    }

    /// True between `start` and `stop`.
    pub fn is_running(&self) -> bool {
        self.lock_state().started
    }

    /// Prevents starting new jobs; the running ones finish normally.
    pub fn pause(&self) {
        self.lock_state().paused = true;
        self.log(LogLevel::Info, "Transfer worker paused.");
    }

    /// Lifts the pause and wakes a drain.
    pub fn resume(self: &Arc<Self>) {
        self.lock_state().paused = false;
        self.log(LogLevel::Info, "Transfer worker resumed.");
        self.wake();
    }

    /// Aborts every running transfer (they go back in the queue) and retries
    /// without waiting out any backoff. Used after the PC wakes, when the
    /// connections the transfers were using are gone even if nothing has
    /// noticed yet: every connection, idle ones included, is closed and
    /// reopened on demand.
    pub fn interrupt(self: &Arc<Self>, reason: &str) {
        self.lock_state().backoff.clear();
        // Idle connections opened before the sleep are as dead as the busy
        // ones; handing one to the next job would stall it until the
        // keepalives give up. They are reopened on demand.
        self.deps.factory.close_all();
        let slots: Vec<Arc<Slot>> = self.lock_state().running.clone();
        if !slots.is_empty() {
            self.log(LogLevel::Warn, &format!("Interrupting {} transfer(s) in flight: {reason}", slots.len()));
            for slot in &slots {
                slot.signal.abort();
            }
        }
        self.wake();
    }

    /// The user cancelling a queue row. A PENDING job is marked ERROR
    /// `Cancelled`, removed from the queue and reported as
    /// `CancelledRemoved`; a TRANSFERRING one is marked ERROR `Cancelled`,
    /// reported as `CancelledRunning` and its transfer aborted (the bytes
    /// already sent stay on the remote, the local source is kept). A job in
    /// any other state is left alone and still answers `ok`. An unknown id
    /// answers `{ ok: false, error: "job not found" }` and touches nothing.
    pub fn cancel(&self, job_id: &str) -> CancelReply {
        let Some(job) = self.deps.queue.get_job(job_id) else {
            return CancelReply { ok: false, error: Some("job not found".to_string()) };
        };
        let cancelled = JobUpdate { status: Some(JobStatus::Error), error_msg: Some(CANCELLED.to_string()), ..JobUpdate::default() };
        match job.status {
            JobStatus::Pending => {
                self.deps.queue.update_job(job_id, cancelled);
                self.deps.queue.remove_job(job_id);
                self.emit(EngineEvent::CancelledRemoved { job_id: job_id.to_string() });
            }
            JobStatus::Transferring => {
                self.deps.queue.update_job(job_id, cancelled);
                let shown = Job { status: JobStatus::Error, error_msg: CANCELLED.to_string(), ..job.clone() };
                self.emit(EngineEvent::CancelledRunning { job_id: job_id.to_string(), job: shown });
                let slot = self.lock_state().running.iter().find(|slot| slot.job_id == job_id).cloned();
                if let Some(slot) = slot {
                    self.log(LogLevel::Info, &format!("Aborting the cancelled transfer of {}", job.filename));
                    slot.signal.abort();
                }
            }
            JobStatus::Done | JobStatus::Error => {}
        }
        CancelReply { ok: true, error: None }
    }

    /// The fallback tick: closes the idle connections (logging `Closed <n>
    /// idle transfer connection(s).`) and drains.
    pub fn poll(self: &Arc<Self>) {
        if !self.is_running() {
            return;
        }
        let closed = self.deps.factory.close_idle();
        if closed > 0 {
            self.log(LogLevel::Info, &format!("Closed {closed} idle transfer connection(s)."));
        }
        self.drain();
    }

    // ----- scheduling -------------------------------------------------

    /// Asks for a drain on the runtime. A caller that queues a job and then
    /// updates it (a resumed target path) in the same breath finishes before
    /// the job starts.
    fn wake(self: &Arc<Self>) {
        {
            let mut state = self.lock_state();
            if state.drain_scheduled {
                return;
            }
            state.drain_scheduled = true;
        }
        let engine = self.clone();
        self.runtime.spawn(async move {
            engine.lock_state().drain_scheduled = false;
            engine.drain();
        });
    }

    fn connection_of(&self, connection_id: Option<&str>) -> Option<Value> {
        connection_id.and_then(|id| (self.deps.get_connection)(id))
    }

    /// A job waits while its connection backs off, or while a running job may
    /// write the same remote file (two writers would interleave their bytes).
    fn may_start(&self, running: &[Arc<Slot>], backoff: &HashMap<String, Backoff>, job: &Job, now: i64) -> bool {
        if running.iter().any(|slot| slot.job_id == job.id) {
            return false;
        }
        if backoff.get(&backoff_key(job.connection_id.as_deref())).is_some_and(|state| state.retry_at > now) {
            return false;
        }
        let targets = remote_targets(self.connection_of(job.connection_id.as_deref()).as_ref(), job);
        !running.iter().any(|slot| {
            let held = slot.targets.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            held.iter().any(|target| targets.contains(target))
        })
    }

    /// Fills every free slot with the oldest job that may start now. Once
    /// nothing is running and nothing more can start, the batch is over and
    /// its notification goes out.
    fn drain(self: &Arc<Self>) {
        let mut launches: Vec<(Job, Arc<Slot>)> = Vec::new();
        let notifications = {
            let mut guard = self.lock_state();
            let state = &mut *guard;
            if state.started && !state.paused {
                let now = self.deps.clock.now_ms();
                while state.running.len() < transfer_concurrency((self.deps.get_concurrency)()) {
                    let next = {
                        let (running, backoff) = (&state.running, &state.backoff);
                        self.deps.queue.get_next_pending(&|candidate| self.may_start(running, backoff, candidate, now))
                    };
                    let Some(job) = next else { break };
                    let connection = self.connection_of(job.connection_id.as_deref());
                    let key = backoff_key(job.connection_id.as_deref());
                    let slot = Arc::new(Slot {
                        job_id: job.id.clone(),
                        connection_id: job.connection_id.clone(),
                        signal: AbortSignal::new(),
                        targets: Mutex::new(remote_targets(connection.as_ref(), &job)),
                        outage: state.backoff.entry(key).or_default().outage,
                        login_reported: AtomicBool::new(false),
                    });
                    state.running.push(slot.clone());
                    launches.push((job, slot));
                }
            }
            if state.running.is_empty() {
                state.outcome.take_notifications()
            } else {
                Vec::new()
            }
        };
        for (title, body) in notifications {
            (self.deps.notify)(&title, &body);
        }
        for (job, slot) in launches {
            let engine = self.clone();
            self.runtime.spawn(async move {
                let _guard = SlotGuard { engine: engine.clone(), job_id: job.id.clone() };
                engine.process_job(job, slot).await;
            });
        }
    }

    // ----- one job ------------------------------------------------------

    async fn process_job(self: &Arc<Self>, job: Job, slot: Arc<Slot>) {
        let connection_text = job.connection_id.as_deref().map_or_else(|| "?".to_string(), short_id);
        self.log(LogLevel::Info, &format!("Transferring: {} [{connection_text}]", job.filename));

        self.mark_transferring(&job);

        let Some(connection) = self.connection_of(job.connection_id.as_deref()) else {
            self.mark_error(&job, "Connection not found or deleted.", self.deps.clock.now_ms(), ErrorEvent::Failed);
            return;
        };

        let backend = match self.deps.factory.create(&connection).await {
            Ok(backend) => backend,
            Err(error) => {
                self.mark_error(&job, &format!("Backend init failed: {}", error.message), self.deps.clock.now_ms(), ErrorEvent::Failed);
                return;
            }
        };

        let settings = FolderModeSettings::from_connection(&connection);
        let queue = self.deps.queue.clone();
        let upload_slot = slot.clone();
        let upload_job = job.clone();
        let upload_connection = connection.clone();
        let options = TransferOptions {
            signal: slot.signal.clone(),
            // Delete-local connections must never skip past or overwrite a
            // remote file this job did not write: the local source is about
            // to be destroyed.
            protect_preexisting: deletes_local_after_upload(&settings),
            rename_duplicates: is_truthy(connection.get("renameDuplicates")),
            // The backend commits its resolved target (possibly a `name (n)`
            // duplicate) before the first byte, so a retry resumes the same
            // path instead of treating its own partial upload as foreign.
            on_upload_start: Arc::new(move |target_rel_path| {
                queue.update_job(&upload_job.id, JobUpdate { target_rel_path: Some(target_rel_path.to_string()), ..JobUpdate::default() });
                let resolved = Job { target_rel_path: Some(target_rel_path.to_string()), ..upload_job.clone() };
                let keys = remote_targets(Some(&upload_connection), &resolved);
                upload_slot.targets.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).extend(keys);
            }),
        };

        let progress = self.progress_handler(&job);
        match backend.transfer(&job, &progress, options).await {
            Ok(outcome) => self.finish_transfer(&job, &connection, &settings, outcome).await,
            Err(error) => self.handle_failure(&job, &slot, &connection, error),
        }
    }

    /// What follows a transfer that ended without error.
    async fn finish_transfer(self: &Arc<Self>, job: &Job, connection: &Value, settings: &FolderModeSettings, outcome: TransferOutcome) {
        if outcome.conflict {
            let connection_name = connection.get("name").and_then(Value::as_str).map(str::to_string);
            self.mark_error(job, CONFLICT_MESSAGE, self.deps.clock.now_ms(), ErrorEvent::Conflict);
            self.lock_state().outcome.failed(&format!("{}: {CONFLICT_MESSAGE}", job.filename));
            let label = connection_name.unwrap_or_else(|| job.connection_id.as_deref().map_or_else(|| "?".to_string(), short_id));
            self.log(LogLevel::Warn, &format!("Duplicate name on remote (not uploaded): {} [{label}]", job.filename));
            (self.deps.activity)(upload_failure_entry(job, CONFLICT_MESSAGE));
            return;
        }

        self.lock_state().backoff.entry(backoff_key(job.connection_id.as_deref())).or_default().failures = 0;
        // A renamed upload landed under `name (n).ext`: report that name.
        let landed_name = outcome
            .renamed_to
            .as_deref()
            .and_then(|renamed| renamed.rsplit('/').next())
            .map_or_else(|| job.filename.clone(), str::to_string);
        let completed = self.mark_done(job, outcome.skipped, &landed_name);

        // The job was cancelled while this transfer was still running. The
        // bytes already written stay on the remote, but the local source must
        // survive: no completion notification, no activity entry, no unlink
        // and no empty-folder prune.
        if !completed {
            self.log(LogLevel::Warn, &format!("Local source kept: transfer for {} was cancelled while in flight.", job.filename));
            return;
        }

        if outcome.skipped {
            self.log(LogLevel::Info, &format!("Skipped (already on remote): {}", job.filename));
        } else {
            self.lock_state().outcome.completed(&landed_name);
            let renamed = if landed_name == job.filename { String::new() } else { format!(" (as {landed_name})") };
            self.log(LogLevel::Info, &format!("Done: {}{renamed}", job.filename));
            (self.deps.activity)(upload_success_entry(Some(connection), job, &landed_name));
        }

        // Delete the local source when the connection is a delete-local flow
        // (move, or mirror_clean's copy-then-clean-local). A skip moved
        // nothing this run, so it normally keeps the source: the remote copy
        // may be someone else's, or a stale stub. The exception is a move
        // resuming its own upload (target set): the same-size remote copy is
        // the one this job finished before the app went down, so the move is
        // completed. mirror_clean only cleans up after a transfer it made.
        // mirror_clean never touches remote files: it only cleans the local side.
        let finishes_resumed_move = outcome.skipped && job.target_rel_path.is_some() && settings.operation.as_deref() == Some("move");
        if deletes_local_after_upload(settings) && (!outcome.skipped || finishes_resumed_move) {
            let trash = self.deps.trash.clone();
            let source = PathBuf::from(&job.src_path);
            let deleted = tokio::task::spawn_blocking(move || delete_local_file(trash.as_ref(), &source)).await;
            match deleted {
                Ok(LocalDelete::Recycled) => self.log(LogLevel::Info, &format!("Recycled local source: {}", job.filename)),
                Ok(LocalDelete::Deleted { reason }) => self.log(
                    LogLevel::Warn,
                    &format!("Deleted local source outright (recycle bin refused: {reason}): {}", job.filename),
                ),
                Ok(LocalDelete::Failed { error }) => {
                    self.log(LogLevel::Warn, &format!("Could not delete local source after transfer: {error}"));
                }
                Err(error) => self.log(LogLevel::Warn, &format!("Could not delete local source after transfer: {error}")),
            }
        }

        // mirror_clean: also prune empty ancestor folders on the local watch
        // tree, unless the connection keeps its folder structure. Gated on
        // the same real-transfer condition as the unlink above.
        if !outcome.skipped && should_prune_empty_dirs(settings) {
            if let Some(watch_root) = connection.get("localFolder").and_then(Value::as_str) {
                let (root, file, log) = (PathBuf::from(watch_root), PathBuf::from(&job.src_path), self.deps.log.clone());
                let _ = tokio::task::spawn_blocking(move || remove_empty_dirs(&root, &file, &log)).await;
            }
        }
    }

    /// What follows a transfer that ended in an error.
    fn handle_failure(self: &Arc<Self>, job: &Job, slot: &Arc<Slot>, connection: &Value, error: TransferError) {
        // A cancelled job stays cancelled whatever its aborted transfer
        // reports; in particular a network error from it never puts it back
        // to PENDING.
        if let Some(current) = self.deps.queue.get_job(&job.id) {
            if current.status == JobStatus::Error {
                self.emit(EngineEvent::CancelledAfterTransfer { job_id: job.id.clone(), job: current });
                self.log(LogLevel::Info, &format!("Cancelled transfer ended: {} ({})", job.filename, error.message));
                return;
            }
        }
        if is_network_error(&error) {
            self.requeue_after_network_failure(job, slot, &error);
            return;
        }
        let error_at = self.deps.clock.now_ms();
        let friendly = friendly_error(&error);
        let connection_name = connection
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| job.connection_id.as_deref().map(short_id))
            .unwrap_or_else(|| "?".to_string());
        let remote_base = job
            .remote_dest
            .clone()
            .or_else(|| connection.pointer("/sftp/remotePath").and_then(Value::as_str).map(str::to_string))
            .or_else(|| connection.pointer("/smb/remotePath").and_then(Value::as_str).map(str::to_string));
        let remote_path = match remote_base {
            Some(base) => {
                let rel = if job.rel_path.is_empty() { &job.filename } else { &job.rel_path };
                collapse_slashes(&format!("{base}/{rel}"))
            }
            None => "?".to_string(),
        };
        self.mark_error(job, &friendly, error_at, ErrorEvent::Failed);
        self.log(
            LogLevel::Error,
            &format!("Failed: {} [{connection_name}] src={} \u{2192} {remote_path} \u{2014} {}", job.filename, job.src_path, error.message),
        );
        // Jobs that were running beside one whose login was rejected fail on
        // the same rejection; that job's notification already spoke for them.
        if friendly == AUTH_FAILED && slot.login_reported.load(Ordering::SeqCst) {
            return;
        }
        self.lock_state().outcome.failed(&format!("{}: {friendly}", job.filename));
        (self.deps.activity)(upload_failure_entry(job, &friendly));
        if friendly == AUTH_FAILED {
            self.fail_pending_after_rejected_login(job, &connection_name, error_at);
        }
    }

    /// A rejected login fails every job still waiting on that connection:
    /// trying the same wrong password once per file can get the PC banned by
    /// the NAS. One notification and activity entry (the failed job's) speak
    /// for all of them, including the jobs running beside it; each row shows
    /// the error. A job queued later tries again.
    fn fail_pending_after_rejected_login(&self, job: &Job, connection_name: &str, error_at: i64) {
        for slot in &self.lock_state().running {
            if slot.connection_id == job.connection_id {
                slot.login_reported.store(true, Ordering::SeqCst);
            }
        }
        let waiting: Vec<Job> = self
            .deps
            .queue
            .list_jobs()
            .into_iter()
            .filter(|candidate| candidate.status == JobStatus::Pending && candidate.connection_id == job.connection_id && candidate.id != job.id)
            .collect();
        for pending in &waiting {
            self.mark_error(pending, AUTH_FAILED, error_at, ErrorEvent::Failed);
        }
        if !waiting.is_empty() {
            self.log(
                LogLevel::Error,
                &format!("Login rejected by {connection_name}: failed {} more queued job(s) without trying them.", waiting.len()),
            );
        }
    }

    /// Puts the job back at PENDING (the next attempt resumes the same target
    /// path) and holds its connection's jobs for a growing pause. An
    /// interrupt asked for on purpose (this engine aborted the transfer)
    /// clears the pause itself, so it retries straight away; an abort the
    /// link reported is an outage.
    fn requeue_after_network_failure(&self, job: &Job, slot: &Slot, error: &TransferError) {
        let interrupted = slot.signal.is_aborted();
        let now = self.deps.clock.now_ms();
        let retry_at = {
            let mut state = self.lock_state();
            let backoff = state.backoff.entry(backoff_key(job.connection_id.as_deref())).or_default();
            if !interrupted && slot.outage == backoff.outage {
                backoff.outage += 1;
                backoff.failures += 1;
                let wait = RETRY_BASE_MS.saturating_mul(1i64 << (backoff.failures - 1).min(20)).min(RETRY_MAX_MS);
                backoff.retry_at = now + wait;
            }
            backoff.retry_at
        };
        self.deps.queue.update_job(&job.id, JobUpdate { status: Some(JobStatus::Pending), progress: Some(0.0), ..JobUpdate::default() });
        self.emit(EngineEvent::Requeued { job: Job { status: JobStatus::Pending, progress: 0.0, ..job.clone() } });
        let wait = if interrupted || retry_at <= now {
            "now".to_string()
        } else {
            format!("in {} s", ((retry_at - now) as f64 / 1000.0).round())
        };
        self.log(LogLevel::Warn, &format!("Connection lost during {}, will retry {wait}: {}", job.filename, error.message));
    }

    /// The progress callback of one job: the stored progress follows every
    /// call, the event is throttled, the final one always goes out.
    fn progress_handler(self: &Arc<Self>, job: &Job) -> impl Fn(u64, u64) + Send + Sync {
        let engine = self.clone();
        let job_id = job.id.clone();
        let last_sent_at = AtomicI64::new(0);
        move |bytes_transferred, total_bytes| {
            let progress = if total_bytes > 0 { bytes_transferred as f64 / total_bytes as f64 } else { 0.0 };
            engine.deps.queue.update_job(&job_id, JobUpdate { progress: Some(progress), ..JobUpdate::default() });

            let now = engine.deps.clock.now_ms();
            let is_final = bytes_transferred >= total_bytes;
            if !is_final && now - last_sent_at.load(Ordering::SeqCst) < PROGRESS_THROTTLE_MS {
                return;
            }
            last_sent_at.store(now, Ordering::SeqCst);
            engine.emit(EngineEvent::Progress(ProgressTick {
                job_id: job_id.clone(),
                percent: (progress * 100.0).round() as u32,
                bytes_transferred,
                total_bytes,
            }));
        }
    }

    fn mark_transferring(&self, job: &Job) {
        self.deps.queue.update_job(&job.id, JobUpdate { status: Some(JobStatus::Transferring), progress: Some(0.0), ..JobUpdate::default() });
        self.emit(EngineEvent::Started { job: Job { status: JobStatus::Transferring, progress: 0.0, ..job.clone() } });
    }

    /// Returns false when the job was cancelled while the transfer was in
    /// flight: the store's terminal status is respected (not overwritten with
    /// DONE) and the renderer is told the job's real current state so it
    /// converges instead of being stranded on the last progress tick.
    fn mark_done(&self, job: &Job, skipped: bool, landed_name: &str) -> bool {
        if let Some(current) = self.deps.queue.get_job(&job.id) {
            if current.status == JobStatus::Error {
                self.emit(EngineEvent::CancelledAfterTransfer { job_id: job.id.clone(), job: current });
                return false;
            }
        }
        self.deps.queue.update_job(&job.id, JobUpdate { status: Some(JobStatus::Done), progress: Some(1.0), ..JobUpdate::default() });
        let done = Job { status: JobStatus::Done, progress: 1.0, ..job.clone() };
        self.emit(if skipped { EngineEvent::Skipped { job: done } } else { EngineEvent::Done { job: done, landed_name: landed_name.to_string() } });
        true
    }

    fn mark_error(&self, job: &Job, message: &str, error_at: i64, event: ErrorEvent) {
        self.deps.queue.update_job(
            &job.id,
            JobUpdate { status: Some(JobStatus::Error), error_msg: Some(message.to_string()), error_at: Some(Some(error_at)), ..JobUpdate::default() },
        );
        let failed = Job { status: JobStatus::Error, error_msg: message.to_string(), error_at: Some(error_at), ..job.clone() };
        let message = message.to_string();
        self.emit(match event {
            ErrorEvent::Failed => EngineEvent::Failed { job: failed, message },
            ErrorEvent::Conflict => EngineEvent::Conflict { job: failed, message },
        });
    }
}

/// Which event an error is reported as.
#[derive(Clone, Copy)]
enum ErrorEvent {
    Failed,
    Conflict,
}

/// The error message of a cancelled job.
const CANCELLED: &str = "Cancelled";

/// The error message of a duplicate name on a delete-local connection.
const CONFLICT_MESSAGE: &str = "Already exists on remote \u{2014} local file kept";

/// Removes the empty ancestor folders of `file_path` up to, never including,
/// `watch_root` (mirror_clean). Folders that still hold anything stay.
fn remove_empty_dirs(watch_root: &Path, file_path: &Path, log: &LogFn) {
    let root = clean_path(watch_root);
    let mut current = clean_path(file_path.parent().unwrap_or(file_path));
    while current != root && current.starts_with(&root) {
        let empty = std::fs::read_dir(&current).map(|mut entries| entries.next().is_none());
        if !matches!(empty, Ok(true)) || std::fs::remove_dir(&current).is_err() {
            break;
        }
        log(LogLevel::Info, &format!("Removed empty dir: {}", current.display()));
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
}

/// `path.resolve` without touching the file system: `.` and `..` resolved.
fn clean_path(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    cleaned
}

/// Calls `tick` every `period` on the current runtime until the handle is
/// dropped or aborted: the app's poll loop (the engine's [`Engine::poll`]
/// every [`POLL_INTERVAL_MS`], the queue's `persist_due` and the feed's
/// `flush_due` every 50 ms).
pub fn spawn_ticker(period: std::time::Duration, tick: impl Fn() + Send + 'static) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick of an interval is immediate; the loop starts a period in.
        interval.tick().await;
        loop {
            interval.tick().await;
            tick();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_truthiness_of_a_config_value() {
        let truthy = |value: Value| is_truthy(Some(&value));
        assert!(truthy(serde_json::json!(true)) && truthy(serde_json::json!("yes")) && truthy(serde_json::json!(2)));
        assert!(!truthy(serde_json::json!(false)) && !truthy(serde_json::json!("")) && !truthy(serde_json::json!(0)));
        assert!(!truthy(Value::Null) && !is_truthy(None));
    }

    #[test]
    fn short_ids_keep_the_first_eight_characters() {
        assert_eq!(short_id("0123456789"), "01234567");
        assert_eq!(short_id("abc"), "abc");
    }

    #[test]
    fn emptied_folders_are_removed_up_to_but_never_including_the_watch_root() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        let sibling = root.path().join("a").join("keep");
        std::fs::create_dir_all(&sibling).unwrap();
        let log: LogFn = Arc::new(|_level, _message| {});

        remove_empty_dirs(root.path(), &nested.join("file.mkv"), &log);

        assert!(!nested.exists(), "the emptied folder goes");
        assert!(sibling.exists() && root.path().join("a").exists(), "a folder that still holds something stays");
        remove_empty_dirs(root.path(), &sibling.join("file.mkv"), &log);
        assert!(!root.path().join("a").exists());
        assert!(root.path().exists(), "the watch root is never removed");
    }

    #[test]
    fn a_path_is_cleaned_lexically() {
        assert_eq!(clean_path(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    }
}
