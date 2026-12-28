//! The engine built the way the app builds it, with the shell faked: the real
//! queue file in a temp folder, the real SFTP backend and pool over the fake
//! NAS, a fake Recycle Bin, and a clock the scenario moves.
//!
//! This is the only file of the contract suite that knows how the engine is
//! put together (the Rust twin of `electron/transfer/contract-harness.js`);
//! the scenarios see only the engine's interface.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tempfile::TempDir;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::transfer::backend::ProtocolFactory;
use winraid_lib::transfer::engine::{CancelReply, Engine, EngineDeps, EngineEvent, POLL_INTERVAL_MS};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::feed::ProgressTick;
use winraid_lib::transfer::local_delete::LocalTrash;
use winraid_lib::transfer::pool::{ConnectionPool, IDLE_CLOSE_MS};
use winraid_lib::transfer::queue::{queue_file, EnqueueOptions, JobQueue, JobUpdate, QueueDeps, QueueStore};
use winraid_lib::transfer::queue_data::Job;
use winraid_lib::transfer::smb::ShareAuth;

use super::nas::{FakeNas, FakeOpener};
use super::{real_sleep, ManualClock};

pub const REMOTE: &str = "/mnt/user/media";
pub const POLL: i64 = POLL_INTERVAL_MS;
pub const BODY_SIZE: usize = 1000;

/// A 1000-byte body of `x`.
pub fn body() -> String {
    "x".repeat(BODY_SIZE)
}

/// The settings the engine reads live.
pub struct ConfigState {
    pub connections: Vec<Value>,
    pub transfer_concurrency: Option<f64>,
}

/// One engine event as the scenarios see it.
#[derive(Clone, Debug, PartialEq)]
pub struct EventRecord {
    pub kind: String,
    pub job_id: String,
    pub landed_name: Option<String>,
    pub message: Option<String>,
    pub tick: Option<ProgressTick>,
}

pub fn event(kind: &str, job_id: &str) -> EventRecord {
    EventRecord { kind: kind.to_string(), job_id: job_id.to_string(), landed_name: None, message: None, tick: None }
}

pub fn event_with_message(kind: &str, job_id: &str, message: &str) -> EventRecord {
    EventRecord { message: Some(message.to_string()), ..event(kind, job_id) }
}

pub fn done_event(job_id: &str, landed_name: &str) -> EventRecord {
    EventRecord { landed_name: Some(landed_name.to_string()), ..event("done", job_id) }
}

/// A Recycle Bin that can refuse.
pub struct FakeTrash {
    pub refused: AtomicBool,
    trashed: Mutex<Vec<String>>,
}

impl FakeTrash {
    pub fn trashed(&self) -> Vec<String> {
        self.trashed.lock().unwrap().clone()
    }
}

impl LocalTrash for FakeTrash {
    fn trash(&self, path: &Path) -> Result<(), String> {
        if self.refused.load(Ordering::SeqCst) {
            return Err("recycle bin unavailable".to_string());
        }
        self.trashed.lock().unwrap().push(path.to_string_lossy().into_owned());
        std::fs::remove_file(path).map_err(|error| error.to_string())
    }
}

/// Never reached: the contract suite runs SFTP connections only.
pub struct NoShares;

impl ShareAuth for NoShares {
    fn net_use(&self, _unc_share: &str, _username: &str, _password: &str) -> Result<(), TransferError> {
        Ok(())
    }
}

/// The default NAS connection record, with `overrides` merged over it.
pub fn nas_connection(watch_dir: &Path, overrides: &Value) -> Value {
    let mut connection = json!({
        "id": "conn-1",
        "type": "sftp",
        "name": "Atlas",
        "localFolder": watch_dir.to_string_lossy(),
        "sftp": { "host": "nas.local", "port": 22, "username": "user", "password": "secret", "remotePath": REMOTE },
    });
    if let (Some(target), Some(extra)) = (connection.as_object_mut(), overrides.as_object()) {
        for (key, value) in extra {
            target.insert(key.clone(), value.clone());
        }
    }
    connection
}

/// A second SFTP connection on another host.
pub fn other_connection() -> Value {
    json!({
        "id": "conn-2", "type": "sftp", "name": "Backup",
        "sftp": { "host": "other.local", "port": 22, "username": "u", "password": "p", "remotePath": "/b" },
    })
}

pub type TestEngine = Engine<ProtocolFactory<FakeOpener>>;

/// What a restart carries over: the folders, the NAS, the settings, the clock.
type Reuse = (Arc<TempDir>, Arc<FakeNas>, Arc<Mutex<ConfigState>>, Arc<ManualClock>);

pub struct Harness {
    pub root: Arc<TempDir>,
    pub watch_dir: PathBuf,
    pub data_dir: PathBuf,
    pub nas: Arc<FakeNas>,
    pub config: Arc<Mutex<ConfigState>>,
    pub clock: Arc<ManualClock>,
    pub queue: Arc<JobQueue>,
    pub engine: Arc<TestEngine>,
    pub trash: Arc<FakeTrash>,
    pub notifications: Arc<Mutex<Vec<(String, String)>>>,
    pub activity: Arc<Mutex<Vec<Value>>>,
    pub logs: Arc<Mutex<Vec<(LogLevel, String)>>>,
    events: Arc<Mutex<Vec<EventRecord>>>,
    quit: bool,
}

impl Harness {
    /// The default NAS connection.
    pub async fn boot() -> Harness {
        Harness::boot_with(json!({})).await
    }

    /// The default NAS connection with `overrides` merged over it
    /// (`operation`, `folderMode`, `renameDuplicates`, `keepEmptyDirs`, ...).
    pub async fn boot_with(overrides: Value) -> Harness {
        Harness::build(None, move |watch_dir| vec![nas_connection(watch_dir, &overrides)]).await
    }

    /// Exactly these connection records.
    pub async fn boot_connections(connections: Vec<Value>) -> Harness {
        Harness::build(None, move |_| connections).await
    }

    async fn build(
        reuse: Option<Reuse>,
        connections: impl FnOnce(&Path) -> Vec<Value>,
    ) -> Harness {
        let (root, nas, config, clock) = match reuse {
            Some(reused) => reused,
            None => {
                let root = Arc::new(tempfile::Builder::new().prefix("winraid-contract-").tempdir().expect("temp folder"));
                let clock = ManualClock::new();
                let nas = FakeNas::new(clock.clone());
                let watch_dir = root.path().join("watch");
                std::fs::create_dir_all(&watch_dir).unwrap();
                let config = Arc::new(Mutex::new(ConfigState { connections: connections(&watch_dir), transfer_concurrency: None }));
                (root, nas, config, clock)
            }
        };
        let watch_dir = root.path().join("watch");
        let data_dir = root.path().join("userData");
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let logs: Arc<Mutex<Vec<(LogLevel, String)>>> = Arc::default();
        let log_sink = logs.clone();
        let log: winraid_lib::transfer::LogFn = Arc::new(move |level, message| {
            log_sink.lock().unwrap().push((level, message.to_string()));
        });
        let counter = Arc::new(AtomicUsize::new(0));
        let queue = JobQueue::open(
            queue_file(&data_dir),
            QueueDeps {
                clock: clock.clone(),
                new_id: Arc::new(move || format!("job-{:04}", counter.fetch_add(1, Ordering::SeqCst) + 1)),
                log: log.clone(),
            },
        );
        let pool = ConnectionPool::new(FakeOpener { nas: nas.clone() }, clock.clone(), IDLE_CLOSE_MS);
        let factory = Arc::new(ProtocolFactory { pool, share_auth: Arc::new(NoShares), log: log.clone() });
        let trash = Arc::new(FakeTrash { refused: AtomicBool::new(false), trashed: Mutex::new(Vec::new()) });
        let notifications: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let activity: Arc<Mutex<Vec<Value>>> = Arc::default();

        let lookup_config = config.clone();
        let concurrency_config = config.clone();
        let notify_sink = notifications.clone();
        let activity_sink = activity.clone();
        let engine = Engine::new(EngineDeps {
            queue: queue.clone() as Arc<dyn QueueStore>,
            factory,
            clock: clock.clone(),
            get_connection: Arc::new(move |id| {
                lookup_config
                    .lock()
                    .unwrap()
                    .connections
                    .iter()
                    .find(|record| record.get("id").and_then(Value::as_str) == Some(id))
                    .cloned()
            }),
            get_concurrency: Arc::new(move || concurrency_config.lock().unwrap().transfer_concurrency),
            notify: Arc::new(move |title, body| notify_sink.lock().unwrap().push((title.to_string(), body.to_string()))),
            activity: Arc::new(move |entry| activity_sink.lock().unwrap().push(entry)),
            log,
            trash: trash.clone(),
        });

        let events: Arc<Mutex<Vec<EventRecord>>> = Arc::default();
        let recorder = events.clone();
        let _unsubscribe = engine.subscribe(Arc::new(move |received: &EngineEvent| {
            let record = match received {
                EngineEvent::Started { job } => event("started", &job.id),
                EngineEvent::Done { job, landed_name } => done_event(&job.id, landed_name),
                EngineEvent::Skipped { job } => event("skipped", &job.id),
                EngineEvent::Conflict { job, message } => event_with_message("conflict", &job.id, message),
                EngineEvent::Failed { job, message } => event_with_message("failed", &job.id, message),
                EngineEvent::Requeued { job } => event("requeued", &job.id),
                EngineEvent::Progress(tick) => EventRecord { tick: Some(tick.clone()), ..event("progress", &tick.job_id) },
                // A cancel of a pending row removes it silently; a running one
                // is reported once.
                EngineEvent::CancelledRunning { job_id, .. } => event("cancelled", job_id),
                EngineEvent::CancelledRemoved { .. } | EngineEvent::CancelledAfterTransfer { .. } => return,
            };
            recorder.lock().unwrap().push(record);
        }));

        Harness { root, watch_dir, data_dir, nas, config, clock, queue, engine, trash, notifications, activity, logs, events, quit: false }
    }

    // --- the engine interface ------------------------------------------

    pub fn start(&self) {
        self.engine.start();
    }

    pub fn stop(&self) {
        self.engine.stop();
    }

    pub fn pause(&self) {
        self.engine.pause();
    }

    pub fn resume(&self) {
        self.engine.resume();
    }

    pub fn interrupt(&self, reason: &str) {
        self.engine.interrupt(reason);
    }

    pub fn cancel(&self, job_id: &str) -> CancelReply {
        self.engine.cancel(job_id)
    }

    /// Queues `src_path` for the first configured connection with the rel path.
    pub fn enqueue(&self, src_path: &Path, rel_path: &str) -> String {
        self.enqueue_with(src_path, EnqueueArgs { rel_path: Some(rel_path.to_string()), ..EnqueueArgs::default() })
    }

    pub fn enqueue_for(&self, src_path: &Path, rel_path: &str, connection_id: &str) -> String {
        self.enqueue_with(
            src_path,
            EnqueueArgs { rel_path: Some(rel_path.to_string()), connection_id: Some(connection_id.to_string()), ..EnqueueArgs::default() },
        )
    }

    pub fn enqueue_with(&self, src_path: &Path, args: EnqueueArgs) -> String {
        let connection_id = args
            .connection_id
            .or_else(|| self.config.lock().unwrap().connections.first().and_then(|record| record.get("id")).and_then(Value::as_str).map(str::to_string));
        let id = self.queue.enqueue(
            &src_path.to_string_lossy(),
            EnqueueOptions { rel_path: args.rel_path, connection_id, remote_dest: args.remote_dest, ..EnqueueOptions::default() },
        );
        if let Some(target) = args.target_rel_path {
            self.queue.update_job(&id, JobUpdate { target_rel_path: Some(target), ..JobUpdate::default() });
        }
        id
    }

    // --- what happened --------------------------------------------------

    pub fn jobs(&self) -> Vec<Job> {
        self.queue.list_jobs()
    }

    pub fn job(&self, id: &str) -> Job {
        self.try_job(id).unwrap_or_else(|| panic!("no job {id}"))
    }

    pub fn try_job(&self, id: &str) -> Option<Job> {
        self.queue.list_jobs().into_iter().find(|job| job.id == id)
    }

    pub fn status(&self, id: &str) -> &'static str {
        self.job(id).status.as_str()
    }

    pub fn events(&self) -> Vec<EventRecord> {
        self.events.lock().unwrap().clone()
    }

    pub fn events_of(&self, kind: &str) -> Vec<EventRecord> {
        self.events().into_iter().filter(|record| record.kind == kind).collect()
    }

    pub fn count_of(&self, kind: &str) -> usize {
        self.events_of(kind).len()
    }

    pub fn started_ids(&self) -> Vec<String> {
        self.events_of("started").into_iter().map(|record| record.job_id).collect()
    }

    pub fn notifications(&self) -> Vec<(String, String)> {
        self.notifications.lock().unwrap().clone()
    }

    pub fn notification(&self, title: &str, body: &str) -> bool {
        self.notifications().iter().any(|(seen_title, seen_body)| seen_title == title && seen_body == body)
    }

    pub fn notifications_titled(&self, title: &str) -> usize {
        self.notifications().iter().filter(|(seen_title, _)| seen_title == title).count()
    }

    pub fn activity(&self) -> Vec<Value> {
        self.activity.lock().unwrap().clone()
    }

    pub fn log_lines(&self) -> Vec<(LogLevel, String)> {
        self.logs.lock().unwrap().clone()
    }

    pub fn trashed(&self) -> Vec<String> {
        self.trash.trashed()
    }

    pub fn refuse_the_bin(&self) {
        self.trash.refused.store(true, Ordering::SeqCst);
    }

    pub fn now(&self) -> i64 {
        self.clock.now()
    }

    // --- local files ----------------------------------------------------

    /// Creates `rel` under the watched folder holding `contents`.
    pub fn local_file(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.watch_dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// A 1000-byte file.
    pub fn local(&self, rel: &str) -> PathBuf {
        self.local_file(rel, &body())
    }

    /// Like [`Harness::local_file`] with both times set to `seconds` since the epoch.
    pub fn local_file_dated(&self, rel: &str, contents: &str, seconds: u64) -> PathBuf {
        let path = self.local_file(rel, contents);
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_accessed(when).set_modified(when)).unwrap();
        path
    }

    pub fn local_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    // --- time -----------------------------------------------------------

    /// Moves the clock `milliseconds`, polling the engine every
    /// [`POLL_INTERVAL_MS`] of it and letting spawned work run.
    pub async fn advance_time(&self, milliseconds: i64) {
        let mut remaining = milliseconds;
        while remaining > 0 {
            let step = remaining.min(POLL);
            self.clock.advance(step);
            self.engine.poll();
            self.queue.persist_due();
            remaining -= step;
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
        }
        tokio::task::yield_now().await;
    }

    async fn settled(&self, predicate: &dyn Fn() -> bool) -> bool {
        for _ in 0..30 {
            if predicate() {
                return true;
            }
            real_sleep(10).await;
        }
        false
    }

    /// Advances one poll at a time until the predicate holds (at most
    /// `polls` polls).
    pub async fn until_polls(&self, polls: usize, predicate: impl Fn() -> bool) {
        for _ in 0..polls {
            if self.settled(&predicate).await {
                return;
            }
            self.advance_time(POLL).await;
        }
        let summary: Vec<(String, &str, String)> =
            self.jobs().iter().map(|job| (job.filename.clone(), job.status.as_str(), job.error_msg.clone())).collect();
        panic!("timed out waiting for the condition; jobs: {summary:?}");
    }

    pub async fn until(&self, predicate: impl Fn() -> bool) {
        self.until_polls(40, predicate).await;
    }

    /// Every job reached DONE or ERROR, and the post-transfer cleanup ran.
    pub async fn drain_polls(&self, polls: usize) {
        self.until_polls(polls, || {
            self.queue.list_jobs().iter().all(|job| matches!(job.status.as_str(), "DONE" | "ERROR"))
        })
        .await;
        real_sleep(60).await;
    }

    pub async fn drain(&self) {
        self.drain_polls(40).await;
    }

    /// Lets in-flight work run for `milliseconds` without waiting for any
    /// condition.
    pub async fn run_for(&self, milliseconds: i64) {
        let mut elapsed = 0;
        while elapsed < milliseconds {
            self.advance_time((milliseconds - elapsed).min(POLL)).await;
            real_sleep(10).await;
            elapsed += POLL;
        }
        real_sleep(40).await;
    }

    pub fn set_concurrency(&self, setting: Option<f64>) {
        self.config.lock().unwrap().transfer_concurrency = setting;
    }

    pub fn add_connection(&self, connection: Value) {
        self.config.lock().unwrap().connections.push(connection);
    }

    // --- quitting -------------------------------------------------------

    /// The app quitting: the queue flushes, the engine stops.
    pub fn quit(&mut self) {
        self.quit = true;
        self.queue.flush();
        self.engine.stop();
    }

    /// Quits and comes back up on the same data folder, NAS, config and clock.
    pub async fn restart(&mut self) -> Harness {
        self.quit();
        Harness::build(
            Some((self.root.clone(), self.nas.clone(), self.config.clone(), self.clock.clone())),
            |_| unreachable!("a restart reuses the config"),
        )
        .await
    }

    /// Ends the scenario: flushes the queue so the folder can go.
    pub fn dispose(&mut self) {
        if !self.quit {
            self.quit();
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// Optional parts of an enqueue.
#[derive(Default)]
pub struct EnqueueArgs {
    pub rel_path: Option<String>,
    pub connection_id: Option<String>,
    pub remote_dest: Option<String>,
    pub target_rel_path: Option<String>,
}
