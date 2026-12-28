//! An in-memory queue and a scripted backend: what the tests that pin the
//! engine alone run it over (the `fakeQueue` / mocked-backend setups of
//! `engine.*.test.js`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::transfer::backend::{Backend, BackendFactory, ProgressFn, TransferOptions, TransferOutcome};
use winraid_lib::transfer::engine::{Engine, EngineDeps, EngineEvent};
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::local_delete::LocalTrash;
use winraid_lib::transfer::queue::{EnqueueOptions, JobUpdate, QueueStore};
use winraid_lib::transfer::queue_data::{Job, JobStatus};

use super::{drive_with_progress, BoxFuture, ManualClock, ProgressSink};

/// A queue that lives in memory and records how the engine used it.
#[derive(Default)]
pub struct FakeQueue {
    jobs: Mutex<Vec<Job>>,
    listeners: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    writes: Mutex<Vec<(String, JobUpdate)>>,
    removed: Mutex<Vec<String>>,
    next_calls: AtomicUsize,
}

pub fn job_fixture(id: &str, src_path: &str, rel_path: &str, connection_id: &str) -> Job {
    Job {
        id: id.to_string(),
        src_path: src_path.to_string(),
        filename: rel_path.rsplit('/').next().unwrap_or(rel_path).to_string(),
        rel_path: rel_path.to_string(),
        size: None,
        status: JobStatus::Pending,
        progress: 0.0,
        error_msg: String::new(),
        error_at: None,
        operation: "copy".to_string(),
        connection_id: Some(connection_id.to_string()),
        remote_dest: None,
        retries: 0,
        created_at: 0,
        target_rel_path: None,
    }
}

impl FakeQueue {
    pub fn with_jobs(jobs: Vec<Job>) -> Arc<FakeQueue> {
        Arc::new(FakeQueue { jobs: Mutex::new(jobs), ..FakeQueue::default() })
    }

    pub fn push(&self, job: Job) {
        self.jobs.lock().unwrap().push(job);
        self.announce();
    }

    fn announce(&self) {
        let listeners: Vec<_> = self.listeners.lock().unwrap().clone();
        for listener in listeners {
            listener();
        }
    }

    /// Every update the engine wrote, in order.
    pub fn writes(&self) -> Vec<(String, JobUpdate)> {
        self.writes.lock().unwrap().clone()
    }

    /// The statuses the engine wrote, in order.
    pub fn statuses_written(&self) -> Vec<JobStatus> {
        self.writes().into_iter().filter_map(|(_, update)| update.status).collect()
    }

    pub fn removed(&self) -> Vec<String> {
        self.removed.lock().unwrap().clone()
    }

    /// How many times the engine asked for the next pending job.
    pub fn next_calls(&self) -> usize {
        self.next_calls.load(Ordering::SeqCst)
    }

    pub fn job(&self, id: &str) -> Job {
        self.jobs.lock().unwrap().iter().find(|job| job.id == id).cloned().unwrap_or_else(|| panic!("no job {id}"))
    }

    pub fn statuses(&self) -> Vec<(String, JobStatus)> {
        self.jobs.lock().unwrap().iter().map(|job| (job.id.clone(), job.status)).collect()
    }
}

impl QueueStore for FakeQueue {
    fn enqueue(&self, src_path: &str, options: EnqueueOptions) -> String {
        let id = format!("job-{}", self.jobs.lock().unwrap().len());
        let rel = options.rel_path.unwrap_or_else(|| src_path.to_string());
        let mut job = job_fixture(&id, src_path, &rel, options.connection_id.as_deref().unwrap_or(""));
        job.remote_dest = options.remote_dest;
        self.push(job);
        id
    }

    fn list_jobs(&self) -> Vec<Job> {
        self.jobs.lock().unwrap().clone()
    }

    fn get_next_pending(&self, accept: &dyn Fn(&Job) -> bool) -> Option<Job> {
        self.next_calls.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().iter().find(|job| job.status == JobStatus::Pending && accept(job)).cloned()
    }

    fn on_pending(&self, listener: Arc<dyn Fn() + Send + Sync>) -> Box<dyn FnOnce() + Send> {
        self.listeners.lock().unwrap().push(listener);
        Box::new(|| {})
    }

    fn update_job(&self, id: &str, fields: JobUpdate) {
        self.writes.lock().unwrap().push((id.to_string(), fields.clone()));
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(job) = jobs.iter_mut().find(|job| job.id == id) {
            if let Some(status) = fields.status {
                job.status = status;
            }
            if let Some(progress) = fields.progress {
                job.progress = progress;
            }
            if let Some(message) = fields.error_msg {
                job.error_msg = message;
            }
            if let Some(error_at) = fields.error_at {
                job.error_at = error_at;
            }
            if let Some(target) = fields.target_rel_path {
                job.target_rel_path = Some(target);
            }
        }
    }

    fn remove_job(&self, id: &str) {
        self.removed.lock().unwrap().push(id.to_string());
        self.jobs.lock().unwrap().retain(|job| !(job.id == id && job.status == JobStatus::Error));
    }
}

/// What a script is called with.
pub struct ScriptCall {
    pub job: Job,
    pub options: TransferOptions,
    pub progress: ProgressSink,
}

type Script = Box<dyn FnOnce(ScriptCall) -> BoxFuture<Result<TransferOutcome, TransferError>> + Send>;

#[derive(Default)]
struct ScriptedState {
    scripts: Mutex<VecDeque<Script>>,
    calls: Mutex<Vec<(Job, TransferOptions)>>,
    created_for: Mutex<Vec<String>>,
    close_idle_calls: AtomicUsize,
    close_all_calls: AtomicUsize,
}

/// A backend factory whose backends run the scripts queued on it, then
/// succeed with an empty outcome.
#[derive(Default)]
pub struct ScriptedFactory {
    state: Arc<ScriptedState>,
}

pub struct ScriptedBackend {
    state: Arc<ScriptedState>,
}

impl ScriptedFactory {
    pub fn new() -> Arc<ScriptedFactory> {
        Arc::new(ScriptedFactory::default())
    }

    /// The next transfer runs `script`.
    pub fn script_next<Behaviour, Fut>(&self, behaviour: Behaviour)
    where
        Behaviour: FnOnce(ScriptCall) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<TransferOutcome, TransferError>> + Send + 'static,
    {
        let boxed: Script = Box::new(move |call| Box::pin(behaviour(call)));
        self.state.scripts.lock().unwrap().push_back(boxed);
    }

    /// The next transfer ends with `outcome`.
    pub fn outcome_next(&self, outcome: TransferOutcome) {
        self.script_next(move |_call| async move { Ok(outcome) });
    }

    /// The next transfer fails with `error`.
    pub fn fail_next(&self, error: TransferError) {
        self.script_next(move |_call| async move { Err(error) });
    }

    /// The next transfer never ends (the abort signal still reaches it).
    pub fn hang_next(&self) {
        self.script_next(|_call| async move { std::future::pending().await });
    }

    /// How the engine called the backend, in order.
    pub fn calls(&self) -> Vec<(Job, TransferOptions)> {
        self.state.calls.lock().unwrap().clone()
    }

    pub fn call_count(&self) -> usize {
        self.state.calls.lock().unwrap().len()
    }

    /// The connection types the engine asked backends for.
    pub fn created_for(&self) -> Vec<String> {
        self.state.created_for.lock().unwrap().clone()
    }

    /// How many times the engine asked the factory to close idle links.
    pub fn close_idle_calls(&self) -> usize {
        self.state.close_idle_calls.load(Ordering::SeqCst)
    }

    /// How many times the engine asked the factory to close every link.
    pub fn close_all_calls(&self) -> usize {
        self.state.close_all_calls.load(Ordering::SeqCst)
    }
}

impl Backend for ScriptedBackend {
    async fn transfer(
        &self,
        job: &Job,
        on_progress: ProgressFn<'_>,
        options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        self.state.calls.lock().unwrap().push((job.clone(), options.clone()));
        let script = self.state.scripts.lock().unwrap().pop_front();
        let job = job.clone();
        drive_with_progress(on_progress, move |progress| {
            let run: BoxFuture<Result<TransferOutcome, TransferError>> = match script {
                Some(script) => script(ScriptCall { job, options, progress }),
                None => Box::pin(async { Ok(TransferOutcome::default()) }),
            };
            run
        })
        .await
    }
}

impl BackendFactory for ScriptedFactory {
    type Backend = ScriptedBackend;

    async fn create(&self, connection: &Value) -> Result<ScriptedBackend, TransferError> {
        let kind = connection.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        self.state.created_for.lock().unwrap().push(kind);
        Ok(ScriptedBackend { state: self.state.clone() })
    }

    fn close_idle(&self) -> usize {
        self.state.close_idle_calls.fetch_add(1, Ordering::SeqCst);
        0
    }

    fn close_all(&self) {
        self.state.close_all_calls.fetch_add(1, Ordering::SeqCst);
    }
}

/// A Recycle Bin that records what it was asked and can be told its answer.
pub struct ScriptedTrash {
    pub result: Mutex<Result<(), String>>,
    pub asked: Mutex<Vec<String>>,
}

impl ScriptedTrash {
    pub fn accepting() -> Arc<ScriptedTrash> {
        Arc::new(ScriptedTrash { result: Mutex::new(Ok(())), asked: Mutex::new(Vec::new()) })
    }

    pub fn refusing(reason: &str) -> Arc<ScriptedTrash> {
        Arc::new(ScriptedTrash { result: Mutex::new(Err(reason.to_string())), asked: Mutex::new(Vec::new()) })
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl LocalTrash for ScriptedTrash {
    fn trash(&self, path: &std::path::Path) -> Result<(), String> {
        self.asked.lock().unwrap().push(path.to_string_lossy().into_owned());
        self.result.lock().unwrap().clone()
    }
}

/// An engine over the scripted pieces.
pub struct ScriptedEngine {
    pub engine: Arc<Engine<ScriptedFactory>>,
    pub queue: Arc<FakeQueue>,
    pub factory: Arc<ScriptedFactory>,
    pub clock: Arc<ManualClock>,
    pub trash: Arc<ScriptedTrash>,
    pub notifications: Arc<Mutex<Vec<(String, String)>>>,
    pub activity: Arc<Mutex<Vec<Value>>>,
    pub logs: Arc<Mutex<Vec<(LogLevel, String)>>>,
    pub events: Arc<Mutex<Vec<EngineEvent>>>,
    pub connections: Arc<Mutex<Vec<Value>>>,
    pub concurrency: Arc<Mutex<Option<f64>>>,
}

impl ScriptedEngine {
    pub fn new(jobs: Vec<Job>, connections: Vec<Value>) -> ScriptedEngine {
        ScriptedEngine::with_trash(jobs, connections, ScriptedTrash::accepting())
    }

    pub fn with_trash(jobs: Vec<Job>, connections: Vec<Value>, trash: Arc<ScriptedTrash>) -> ScriptedEngine {
        let queue = FakeQueue::with_jobs(jobs);
        let factory = ScriptedFactory::new();
        let clock = ManualClock::new();
        let notifications: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let activity: Arc<Mutex<Vec<Value>>> = Arc::default();
        let logs: Arc<Mutex<Vec<(LogLevel, String)>>> = Arc::default();
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::default();
        let connections = Arc::new(Mutex::new(connections));
        let concurrency: Arc<Mutex<Option<f64>>> = Arc::default();

        let lookup = connections.clone();
        let read_concurrency = concurrency.clone();
        let notify_sink = notifications.clone();
        let activity_sink = activity.clone();
        let log_sink = logs.clone();
        let engine = Engine::new(EngineDeps {
            queue: queue.clone() as Arc<dyn QueueStore>,
            factory: factory.clone(),
            clock: clock.clone(),
            get_connection: Arc::new(move |id| {
                lookup.lock().unwrap().iter().find(|record| record.get("id").and_then(Value::as_str) == Some(id)).cloned()
            }),
            get_concurrency: Arc::new(move || *read_concurrency.lock().unwrap()),
            notify: Arc::new(move |title, body| notify_sink.lock().unwrap().push((title.to_string(), body.to_string()))),
            activity: Arc::new(move |entry| activity_sink.lock().unwrap().push(entry)),
            log: Arc::new(move |level, message| log_sink.lock().unwrap().push((level, message.to_string()))),
            trash: trash.clone(),
        });
        let recorder = events.clone();
        let _unsubscribe = engine.subscribe(Arc::new(move |received: &EngineEvent| recorder.lock().unwrap().push(received.clone())));
        ScriptedEngine { engine, queue, factory, clock, trash, notifications, activity, logs, events, connections, concurrency }
    }

    /// Moves the clock and polls the engine, letting spawned work run.
    pub async fn advance(&self, milliseconds: i64) {
        let mut remaining = milliseconds;
        while remaining > 0 {
            let step = remaining.min(800);
            self.clock.advance(step);
            self.engine.poll();
            remaining -= step;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            super::real_sleep(5).await;
        }
    }

    /// Lets spawned work run without moving the clock.
    pub async fn settle(&self) {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        super::real_sleep(20).await;
    }

    pub fn notifications(&self) -> Vec<(String, String)> {
        self.notifications.lock().unwrap().clone()
    }

    pub fn activity(&self) -> Vec<Value> {
        self.activity.lock().unwrap().clone()
    }

    pub fn log_lines(&self) -> Vec<(LogLevel, String)> {
        self.logs.lock().unwrap().clone()
    }

    pub fn events(&self) -> Vec<EngineEvent> {
        self.events.lock().unwrap().clone()
    }
}

/// A connection record shaped like the default SFTP one.
pub fn sftp_connection(id: &str, extra: Value) -> Value {
    let mut record = json!({ "id": id, "type": "sftp", "name": "NAS", "sftp": { "host": "nas.local", "port": 22, "remotePath": "/backups" } });
    if let (Some(target), Some(fields)) = (record.as_object_mut(), extra.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
    record
}
