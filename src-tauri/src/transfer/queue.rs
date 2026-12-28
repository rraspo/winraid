//! The persisted job queue, from `electron/queue.js`: an in-memory list of
//! jobs mirrored to `queue.json` in the app's user-data folder.
//!
//! Persistence. Every mutation marks the store dirty; the write is debounced:
//! [`JobQueue::persist_due`] writes the file once the oldest unwritten change
//! is [`PERSIST_DEBOUNCE_MS`] old (so a burst of progress updates is one
//! write of the final state). [`JobQueue::flush`] writes at once and is what
//! the app calls on quit. A write goes to `queue.json.tmp` and is renamed
//! over `queue.json`, so a crash never leaves half a file. Nothing is written
//! when nothing changed.
//!
//! Load. A missing or unparseable file is an empty queue. A job found
//! `TRANSFERRING` means the process died mid-transfer: it comes back
//! `PENDING`, the store logs the warning
//! `Recovered <n> interrupted transfer(s) — re-queued as PENDING` and marks
//! itself dirty.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::desktop::logger::LogLevel;

use super::queue_data::{normalize_queue_data, queue_file_value, ClearedEntry, Job, JobStatus, QueueData, MAX_CLEARED_ENTRIES};
use super::{Clock, LogFn};

/// How long a change waits for further changes before it is written.
pub const PERSIST_DEBOUNCE_MS: i64 = 200;

/// The queue file inside the app's user-data folder: `queue.json`.
pub fn queue_file(user_data: &std::path::Path) -> PathBuf {
    user_data.join("queue.json")
}

/// Options of [`QueueStore::enqueue`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnqueueOptions {
    /// Remote path relative to the connection root; defaults to the file name.
    pub rel_path: Option<String>,
    /// `copy` (default) or `move`.
    pub operation: Option<String>,
    pub connection_id: Option<String>,
    pub size: Option<u64>,
    /// A drag-and-drop job's destination folder on the remote.
    pub remote_dest: Option<String>,
}

/// A partial update: only the fields that are `Some` are written. Any other
/// job field is out of reach of an update.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobUpdate {
    pub status: Option<JobStatus>,
    pub progress: Option<f64>,
    pub error_msg: Option<String>,
    /// `Some(None)` clears the timestamp.
    pub error_at: Option<Option<i64>>,
    pub retries: Option<u32>,
    pub target_rel_path: Option<String>,
}

/// What the engine needs from the queue. [`JobQueue`] is the real one; the
/// engine tests use an in-memory one.
pub trait QueueStore: Send + Sync {
    /// Adds a PENDING job (progress 0, retries 0, `createdAt` from the clock)
    /// and tells the `on_pending` listeners. The `filename` is the last
    /// component of `src_path`, split on `/` or `\`. Returns the new id.
    fn enqueue(&self, src_path: &str, options: EnqueueOptions) -> String;

    /// Every job, newest first (by `createdAt`; equal times keep their order
    /// in the queue).
    fn list_jobs(&self) -> Vec<Job>;

    /// The job `id`, or `None`. The engine asks for one job after every
    /// transfer, so a store with many jobs should not copy them all to answer.
    fn get_job(&self, id: &str) -> Option<Job> {
        self.list_jobs().into_iter().find(|job| job.id == id)
    }

    /// The oldest PENDING job (by `createdAt`; equal times keep queue order)
    /// that `accept` takes, or `None`.
    fn get_next_pending(&self, accept: &dyn Fn(&Job) -> bool) -> Option<Job>;

    /// Registers a listener told whenever a job becomes PENDING (queued or
    /// retried). The returned function unsubscribes it.
    fn on_pending(&self, listener: Arc<dyn Fn() + Send + Sync>) -> Box<dyn FnOnce() + Send>;

    /// Writes the `Some` fields of `fields` into job `id`. An unknown id does
    /// nothing. The transition into DONE (from any other status) adds one to
    /// the lifetime counter, once: setting DONE on a DONE job does not.
    fn update_job(&self, id: &str, fields: JobUpdate);

    /// Removes the job `id` when it is in ERROR; any other job, or an
    /// unknown id, is left alone.
    fn remove_job(&self, id: &str);
}

/// What the real queue needs from the app.
#[derive(Clone)]
pub struct QueueDeps {
    pub clock: Arc<dyn Clock>,
    /// A fresh unique id per call (a UUID in the app).
    pub new_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub log: LogFn,
}

type PendingListener = Arc<dyn Fn() + Send + Sync>;

struct QueueState {
    jobs: Vec<Job>,
    lifetime_completed: u64,
    cleared: Vec<ClearedEntry>,
    /// When the oldest change not yet written happened.
    dirty_since: Option<i64>,
    write_count: usize,
}

impl QueueState {
    fn mark_dirty(&mut self, now: i64) {
        self.dirty_since.get_or_insert(now);
    }
}

/// The queue backed by `queue.json`.
pub struct JobQueue {
    path: PathBuf,
    deps: QueueDeps,
    state: Mutex<QueueState>,
    /// Held while a write is prepared and done, so two writes never swap.
    write_order: Mutex<()>,
    listeners: Arc<Mutex<Vec<(u64, PendingListener)>>>,
    next_listener: AtomicU64,
}

fn short_id(id: &str) -> &str {
    let end = id.char_indices().nth(8).map_or(id.len(), |(index, _)| index);
    &id[..end]
}

impl JobQueue {
    /// Loads `path` (see the module docs). The parent folder is created when
    /// missing.
    pub fn open(path: PathBuf, deps: QueueDeps) -> Arc<JobQueue> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let raw = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null);
        let QueueData { mut jobs, lifetime_completed, cleared } = normalize_queue_data(&raw);

        // A job left TRANSFERRING means the process died mid-transfer: it is
        // picked up again on this run.
        let mut recovered = 0;
        for job in jobs.iter_mut().filter(|job| job.status == JobStatus::Transferring) {
            job.status = JobStatus::Pending;
            recovered += 1;
        }
        let mut state = QueueState { jobs, lifetime_completed, cleared, dirty_since: None, write_count: 0 };
        if recovered > 0 {
            state.mark_dirty(deps.clock.now_ms());
            (deps.log)(LogLevel::Warn, &format!("Recovered {recovered} interrupted transfer(s) — re-queued as PENDING"));
        }
        (deps.log)(LogLevel::Info, &format!("Queue loaded: {}", path.display()));
        Arc::new(JobQueue {
            path,
            deps,
            state: Mutex::new(state),
            write_order: Mutex::new(()),
            listeners: Arc::default(),
            next_listener: AtomicU64::new(0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn now(&self) -> i64 {
        self.deps.clock.now_ms()
    }

    fn log(&self, level: LogLevel, message: &str) {
        (self.deps.log)(level, message);
    }

    /// Tells the `on_pending` listeners; never called with a lock held.
    fn announce_pending(&self) {
        let listeners: Vec<PendingListener> =
            self.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().map(|(_, listener)| listener.clone()).collect();
        for listener in listeners {
            listener();
        }
    }

    /// True when an in-flight job (PENDING or TRANSFERRING) exists for
    /// `src_path`; with a `connection_id` the job's connection must match
    /// too, without one any connection matches. DONE and ERROR jobs are not
    /// active.
    pub fn has_active_job(&self, src_path: &str, connection_id: Option<&str>) -> bool {
        self.lock().jobs.iter().any(|job| {
            job.src_path == src_path
                && matches!(job.status, JobStatus::Pending | JobStatus::Transferring)
                && connection_id.is_none_or(|wanted| job.connection_id.as_deref() == Some(wanted))
        })
    }

    /// True when a rescan should leave `src_path` alone: a PENDING,
    /// TRANSFERRING or DONE job exists for it (matching `connection_id` when
    /// given), or a tombstone from `clear_done` does. ERROR jobs do not count,
    /// so the file is detected and retried.
    pub fn should_skip_on_rescan(&self, src_path: &str, connection_id: Option<&str>) -> bool {
        let state = self.lock();
        let matches_connection = |recorded: Option<&str>| connection_id.is_none_or(|wanted| recorded == Some(wanted));
        let job_match = state.jobs.iter().any(|job| {
            job.src_path == src_path
                && matches_connection(job.connection_id.as_deref())
                && matches!(job.status, JobStatus::Pending | JobStatus::Transferring | JobStatus::Done)
        });
        job_match || state.cleared.iter().any(|entry| entry.src_path == src_path && matches_connection(entry.connection_id.as_deref()))
    }

    /// Transfers that ever reached DONE; survives `clear_done` and restarts.
    pub fn lifetime_completed(&self) -> u64 {
        self.lock().lifetime_completed
    }

    /// Lowers the lifetime counter by `amount` rounded down; a negative or
    /// non-finite amount lowers nothing; the counter never goes below 0.
    /// Returns the new value.
    pub fn reduce_lifetime_completed(&self, amount: f64) -> u64 {
        let decrease = if amount.is_finite() { amount.floor().max(0.0) as u64 } else { 0 };
        let now = self.now();
        let mut state = self.lock();
        if decrease > 0 {
            state.lifetime_completed = state.lifetime_completed.saturating_sub(decrease);
            state.mark_dirty(now);
        }
        state.lifetime_completed
    }

    /// Puts job `id` back to PENDING: progress 0, `errorMsg` empty, `errorAt`
    /// null, `retries` plus one; tells the `on_pending` listeners. Any job
    /// status is accepted (the caller offers it for ERROR rows); an unknown
    /// id does nothing.
    pub fn retry_job(&self, id: &str) {
        let now = self.now();
        let attempt = {
            let mut state = self.lock();
            let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) else { return };
            job.status = JobStatus::Pending;
            job.progress = 0.0;
            job.error_msg = String::new();
            job.error_at = None;
            job.retries += 1;
            let attempt = job.retries;
            state.mark_dirty(now);
            attempt
        };
        self.log(LogLevel::Info, &format!("Retrying job {} (attempt {attempt})", short_id(id)));
        self.announce_pending();
    }

    /// Removes every DONE job and records a tombstone for each (one per
    /// connection and source path, the newest kept; at most
    /// `MAX_CLEARED_ENTRIES`, dropping the oldest).
    pub fn clear_done(&self) {
        let now = self.now();
        let removed = {
            let mut state = self.lock();
            let (done, kept): (Vec<Job>, Vec<Job>) = std::mem::take(&mut state.jobs).into_iter().partition(|job| job.status == JobStatus::Done);
            state.jobs = kept;
            for job in &done {
                state.cleared.retain(|entry| !(entry.src_path == job.src_path && entry.connection_id == job.connection_id));
                state.cleared.push(ClearedEntry { src_path: job.src_path.clone(), connection_id: job.connection_id.clone(), cleared_at: now });
            }
            if state.cleared.len() > MAX_CLEARED_ENTRIES {
                let excess = state.cleared.len() - MAX_CLEARED_ENTRIES;
                state.cleared.drain(..excess);
            }
            state.mark_dirty(now);
            done.len()
        };
        self.log(LogLevel::Info, &format!("Cleared {removed} completed job(s)."));
    }

    /// Removes the PENDING and ERROR jobs whose source file `exists` says is
    /// gone (TRANSFERRING and DONE are never touched, and no tombstone is
    /// recorded) and returns their ids.
    pub fn clear_stale(&self, exists: &dyn Fn(&str) -> bool) -> Vec<String> {
        // The file system is asked without the queue locked: a slow drive
        // must not hold the engine up.
        let candidates: Vec<(String, String)> = self
            .lock()
            .jobs
            .iter()
            .filter(|job| matches!(job.status, JobStatus::Pending | JobStatus::Error))
            .map(|job| (job.id.clone(), job.src_path.clone()))
            .collect();
        let gone: Vec<String> = candidates.into_iter().filter(|(_, src_path)| !exists(src_path)).map(|(id, _)| id).collect();
        if gone.is_empty() {
            return Vec::new();
        }
        let now = self.now();
        let removed: Vec<String> = {
            let mut state = self.lock();
            let mut removed = Vec::new();
            state.jobs.retain(|job| {
                let stale = gone.contains(&job.id) && matches!(job.status, JobStatus::Pending | JobStatus::Error);
                if stale {
                    removed.push(job.id.clone());
                }
                !stale
            });
            if !removed.is_empty() {
                state.mark_dirty(now);
            }
            removed
        };
        if !removed.is_empty() {
            self.log(LogLevel::Info, &format!("Cleared {} stale job(s) whose source files no longer exist.", removed.len()));
        }
        removed
    }

    /// Writes the file when a change has waited [`PERSIST_DEBOUNCE_MS`]
    /// (measured on the injected clock). Call it every few tens of
    /// milliseconds while the app runs.
    pub fn persist_due(&self) {
        let now = self.now();
        let due = self.lock().dirty_since.is_some_and(|since| now - since >= PERSIST_DEBOUNCE_MS);
        if due {
            self.write();
        }
    }

    /// Writes the file now if anything changed since the last write (the
    /// app's quit handler).
    pub fn flush(&self) {
        if self.lock().dirty_since.is_some() {
            self.write();
        }
    }

    /// How many times the file was written since `open`.
    pub fn write_count(&self) -> usize {
        self.lock().write_count
    }

    /// Serialises the current state and replaces the file with it.
    fn write(&self) {
        let _order = self.write_order.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let text = {
            let mut state = self.lock();
            if state.dirty_since.is_none() {
                return;
            }
            let data = QueueData { jobs: state.jobs.clone(), lifetime_completed: state.lifetime_completed, cleared: state.cleared.clone() };
            state.dirty_since = None;
            serde_json::to_string_pretty(&queue_file_value(&data)).unwrap_or_default()
        };
        let temporary = self.path.with_extension("json.tmp");
        let written = std::fs::write(&temporary, text).and_then(|()| std::fs::rename(&temporary, &self.path));
        match written {
            Ok(()) => self.lock().write_count += 1,
            Err(error) => {
                // Keep the change pending so the next tick tries again.
                let now = self.now();
                self.lock().mark_dirty(now);
                self.log(LogLevel::Warn, &format!("The queue could not be saved: {error}"));
            }
        }
    }
}

impl QueueStore for JobQueue {
    fn enqueue(&self, src_path: &str, options: EnqueueOptions) -> String {
        let id = (self.deps.new_id)();
        let filename = src_path.rsplit(['/', '\\']).next().unwrap_or(src_path).to_string();
        let now = self.now();
        let job = Job {
            id: id.clone(),
            src_path: src_path.to_string(),
            rel_path: options.rel_path.unwrap_or_else(|| filename.clone()),
            filename: filename.clone(),
            size: options.size,
            status: JobStatus::Pending,
            progress: 0.0,
            error_msg: String::new(),
            error_at: None,
            operation: options.operation.unwrap_or_else(|| "copy".to_string()),
            connection_id: options.connection_id,
            remote_dest: options.remote_dest,
            retries: 0,
            created_at: now,
            target_rel_path: None,
        };
        {
            let mut state = self.lock();
            state.jobs.push(job);
            state.mark_dirty(now);
        }
        self.log(LogLevel::Info, &format!("Queued: {filename} ({})", short_id(&id)));
        self.announce_pending();
        id
    }

    fn list_jobs(&self) -> Vec<Job> {
        let mut jobs = self.lock().jobs.clone();
        // A stable sort: jobs created in the same millisecond keep their order.
        jobs.sort_by_key(|job| std::cmp::Reverse(job.created_at));
        jobs
    }

    fn get_job(&self, id: &str) -> Option<Job> {
        self.lock().jobs.iter().find(|job| job.id == id).cloned()
    }

    fn get_next_pending(&self, accept: &dyn Fn(&Job) -> bool) -> Option<Job> {
        let state = self.lock();
        let mut pending: Vec<(i64, usize)> =
            state.jobs.iter().enumerate().filter(|(_, job)| job.status == JobStatus::Pending).map(|(index, job)| (job.created_at, index)).collect();
        // Oldest first; equal times keep queue order.
        pending.sort();
        pending.into_iter().map(|(_, index)| &state.jobs[index]).find(|job| accept(job)).cloned()
    }

    fn on_pending(&self, listener: Arc<dyn Fn() + Send + Sync>) -> Box<dyn FnOnce() + Send> {
        let id = self.next_listener.fetch_add(1, Ordering::SeqCst);
        self.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((id, listener));
        let listeners = self.listeners.clone();
        Box::new(move || listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(listener_id, _)| *listener_id != id))
    }

    fn update_job(&self, id: &str, fields: JobUpdate) {
        let now = self.now();
        let mut state = self.lock();
        let Some(position) = state.jobs.iter().position(|job| job.id == id) else { return };
        let became_done = fields.status == Some(JobStatus::Done) && state.jobs[position].status != JobStatus::Done;
        let job = &mut state.jobs[position];
        if let Some(status) = fields.status {
            job.status = status;
        }
        if let Some(progress) = fields.progress {
            job.progress = progress;
        }
        if let Some(error_msg) = fields.error_msg {
            job.error_msg = error_msg;
        }
        if let Some(error_at) = fields.error_at {
            job.error_at = error_at;
        }
        if let Some(retries) = fields.retries {
            job.retries = retries;
        }
        if let Some(target) = fields.target_rel_path {
            job.target_rel_path = Some(target);
        }
        if became_done {
            state.lifetime_completed += 1;
        }
        state.mark_dirty(now);
    }

    fn remove_job(&self, id: &str) {
        let now = self.now();
        let filename = {
            let mut state = self.lock();
            let Some(position) = state.jobs.iter().position(|job| job.id == id && job.status == JobStatus::Error) else { return };
            let removed = state.jobs.remove(position);
            state.mark_dirty(now);
            removed.filename
        };
        self.log(LogLevel::Info, &format!("Removed errored job {id} ({filename})."));
    }
}
