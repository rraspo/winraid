//! The transfer engine as the app runs it: the queue read from and written to
//! `queue.json`, the engine over the real SFTP and SMB backends, and the
//! renderer feed, wired to the desktop (events, notifications, activity,
//! logs) and driven by background tickers. Also the Tauri commands of the
//! `queue:` domain; their logic is in [`super::commands`].

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::OsRng;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};
use tokio::task::JoinHandle;

use crate::commands::{CommandError, ConfigStore};
use crate::config::HostKeyVerdict;
use crate::desktop::logger::LogLevel;
use crate::desktop::notifications::notify;
use crate::remote::ssh::{host_key_changed_message, HostKeyCheck};
use crate::shell::{self, TauriNotifier};

use super::backend::ProtocolFactory;
use super::commands as handlers;
use super::concurrency::concurrency_setting;
use super::engine::{spawn_ticker, Engine, EngineDeps, POLL_INTERVAL_MS};
use super::feed::{forward_to_feed, RendererFeed, FEED_INTERVAL_MS};
use super::local_delete::SystemTrash;
use super::pool::{ConnectionPool, IDLE_CLOSE_MS};
use super::queue::{queue_file, JobQueue, QueueDeps, QueueStore};
use super::queue_data::JobStatus;
use super::sftp::RusshLinkOpener;
use super::sink::{already_transferred, EngineSink, SinkHooks};
use super::smb::NetUse;
use super::{Clock, LogFn, SystemClock};
use crate::watcher::hub::AlreadyTransferred;
use crate::watcher::service::{ConnectionFn, FileReadySink};

pub type AppEngine = Engine<ProtocolFactory<RusshLinkOpener>>;

/// How often the queue's debounced write and the renderer feed are checked.
const HOUSEKEEPING_PERIOD: Duration = Duration::from_millis(50);

/// A gap this long between two engine ticks means the PC was asleep.
const SLEEP_GAP_MS: i64 = 15_000;

/// The queue, engine and feed of the running app.
pub struct TransferRuntime {
    pub queue: Arc<JobQueue>,
    pub engine: Arc<AppEngine>,
    pub feed: Arc<RendererFeed>,
    tickers: Mutex<Vec<JoinHandle<()>>>,
}

/// A fresh random UUID (version 4) as text.
fn new_job_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    uuid_v4_text(bytes)
}

/// The version 4 UUID text of 16 random bytes.
fn uuid_v4_text(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// Whether the wall clock jumped further than a running engine could have
/// stalled: the machine slept between the two ticks.
fn slept_between(previous_tick_ms: i64, now_ms: i64) -> bool {
    now_ms - previous_tick_ms > SLEEP_GAP_MS
}

/// The host key check of a transfer connection: a pinned key must match, a
/// host that was never pinned is accepted without recording anything (only
/// the browser pins on first use).
fn host_key_check(app: &AppHandle) -> HostKeyCheck {
    let app = app.clone();
    Arc::new(move |host, port, raw_key| {
        let verdict = app
            .state::<ConfigStore>()
            .with(|config| {
                config
                    .verify_host_key(host, Some(port), raw_key, false)
                    .map_err(|error| CommandError { code: "CONFIG_WRITE_FAILED", message: error.to_string() })
            })
            .map_err(|error| error.message)?;
        match verdict {
            HostKeyVerdict::Changed { pinned, presented } => Err(host_key_changed_message(host, &pinned, &presented)),
            _ => Ok(()),
        }
    })
}

impl TransferRuntime {
    /// Opens the queue in `user_data` and starts the engine's tickers. The
    /// engine itself starts when something is queued or a watcher starts.
    pub fn open(app: &AppHandle, user_data: &Path) -> TransferRuntime {
        let log_app = app.clone();
        let log: LogFn = Arc::new(move |level, message| shell::log(&log_app, level, message));
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let app = app.clone();
        let queue_path = queue_file(user_data);
        // The engine and the tickers live on the app's async runtime.
        tauri::async_runtime::block_on(async move {
            let queue = JobQueue::open(
                queue_path,
                QueueDeps { clock: clock.clone(), new_id: Arc::new(new_job_id), log: log.clone() },
            );
            let opener = RusshLinkOpener::new(host_key_check(&app)).with_log(log.clone());
            let pool = ConnectionPool::new(opener, clock.clone(), IDLE_CLOSE_MS);
            let factory = Arc::new(ProtocolFactory { pool, share_auth: Arc::new(NetUse::new(log.clone())), log: log.clone() });

            let connection_app = app.clone();
            let concurrency_app = app.clone();
            let notify_app = app.clone();
            let activity_app = app.clone();
            let engine = Engine::new(EngineDeps {
                queue: queue.clone(),
                factory,
                clock: clock.clone(),
                get_connection: Arc::new(move |id| connection_app.state::<ConfigStore>().connection(id).ok().flatten()),
                get_concurrency: Arc::new(move || {
                    concurrency_setting(&concurrency_app.state::<ConfigStore>().get("transferConcurrency").unwrap_or(Value::Null))
                }),
                notify: Arc::new(move |title, body| notify(&TauriNotifier::new(&notify_app), title, body)),
                activity: Arc::new(move |entry| shell::record_activity(&activity_app, entry)),
                log: log.clone(),
                trash: Arc::new(SystemTrash),
            });

            let feed_app = app.clone();
            let feed = Arc::new(RendererFeed::new(
                Arc::new(move |channel, payload| {
                    let _ = feed_app.emit(channel, payload);
                }),
                clock.clone(),
                FEED_INTERVAL_MS,
            ));
            let _ = engine.subscribe(forward_to_feed(feed.clone()));

            let last_tick = AtomicI64::new(clock.now_ms());
            let (tick_engine, tick_clock) = (engine.clone(), clock.clone());
            let engine_ticker = spawn_ticker(Duration::from_millis(POLL_INTERVAL_MS as u64), move || {
                let now = tick_clock.now_ms();
                // Sleep kills the connection an upload was using without
                // anything noticing; restart at once rather than wait for the
                // keepalives to time it out.
                if slept_between(last_tick.swap(now, Ordering::SeqCst), now) {
                    tick_engine.interrupt("system resumed from sleep");
                }
                tick_engine.poll();
            });
            let (housekeeping_queue, housekeeping_feed) = (queue.clone(), feed.clone());
            let housekeeping_ticker = spawn_ticker(HOUSEKEEPING_PERIOD, move || {
                housekeeping_queue.persist_due();
                housekeeping_feed.flush_due();
            });

            TransferRuntime { queue, engine, feed, tickers: Mutex::new(vec![engine_ticker, housekeeping_ticker]) }
        })
    }

    /// Starts the engine when anything is waiting: jobs left PENDING by the
    /// last session, or by a watcher that was stopped.
    pub fn kick_pending(&self) {
        if self.queue.list_jobs().iter().any(|job| job.status == JobStatus::Pending) {
            self.engine.start();
        }
    }

    /// Quit: stops the engine (closing its connections), the tickers, and
    /// writes the queue out.
    pub fn shutdown(&self) {
        self.engine.stop();
        for ticker in self.tickers.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).drain(..) {
            ticker.abort();
        }
        self.feed.flush();
        self.queue.flush();
    }

    /// The watcher's sink for detected files.
    pub fn sink(self: &Arc<Self>, connection: ConnectionFn, log: LogFn) -> Box<dyn FileReadySink> {
        let announce = self.clone();
        let start = self.clone();
        Box::new(EngineSink::new(
            self.queue.clone(),
            connection,
            SinkHooks {
                announce_added: Arc::new(move |job_id| announce.feed.now("queue:updated", json!({ "type": "added", "jobId": job_id }))),
                start_engine: Arc::new(move || start.engine.start()),
                file_size: Arc::new(|path| std::fs::metadata(path).ok().map(|metadata| metadata.len())),
            },
            log,
        ))
    }

    /// The watcher hub's check for files the queue already knows.
    pub fn already_transferred(&self) -> AlreadyTransferred {
        already_transferred(self.queue.clone())
    }

    fn push(&self, updates: &[Value]) {
        for update in updates {
            self.feed.now("queue:updated", update.clone());
        }
    }
}

fn unavailable() -> CommandError {
    CommandError { code: "QUEUE_UNAVAILABLE", message: "The transfer queue could not be opened.".to_string() }
}

fn runtime(app: &AppHandle) -> Result<Arc<TransferRuntime>, CommandError> {
    app.try_state::<Arc<TransferRuntime>>().map(|state| state.inner().clone()).ok_or_else(unavailable)
}

fn connection_records(app: &AppHandle) -> Vec<Value> {
    app.state::<ConfigStore>().get("connections").and_then(|value| value.as_array().cloned()).unwrap_or_default()
}

/// Sends the outcome's updates and returns its reply.
fn conclude(runtime: &TransferRuntime, outcome: handlers::CommandOutcome) -> Value {
    runtime.push(&outcome.updates);
    outcome.reply
}

#[tauri::command]
pub fn queue_list(app: AppHandle) -> Result<Value, CommandError> {
    Ok(handlers::queue_list(&runtime(&app)?.queue))
}

#[tauri::command]
pub fn queue_stats(app: AppHandle) -> Result<Value, CommandError> {
    Ok(handlers::queue_stats(&runtime(&app)?.queue))
}

#[tauri::command]
pub fn queue_reduce_completed(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    Ok(conclude(&runtime, handlers::queue_reduce_completed(&runtime.queue, &args)))
}

#[tauri::command]
pub fn queue_retry(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    Ok(conclude(&runtime, handlers::queue_retry(&runtime.queue, &args)))
}

#[tauri::command]
pub fn queue_remove(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    Ok(conclude(&runtime, handlers::queue_remove(&runtime.queue, &args)))
}

#[tauri::command]
pub fn queue_clear_done(app: AppHandle) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    Ok(conclude(&runtime, handlers::queue_clear_done(&runtime.queue)))
}

#[tauri::command]
pub fn queue_clear_stale(app: AppHandle) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    Ok(conclude(&runtime, handlers::queue_clear_stale(&runtime.queue, &|path| Path::new(path).exists())))
}

#[tauri::command]
pub async fn queue_enqueue_batch(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    let connections = connection_records(&app);
    let queue = runtime.queue.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || handlers::queue_enqueue_batch(&queue, &connections, &args))
        .await
        .map_err(|error| CommandError { code: "QUEUE_FAILED", message: error.to_string() })?;
    let accepted = outcome.reply.get("ok") == Some(&Value::Bool(true));
    let reply = conclude(&runtime, outcome);
    if accepted {
        runtime.engine.start();
    }
    Ok(reply)
}

#[tauri::command]
pub async fn queue_drop_upload(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    let connections = connection_records(&app);
    let queue = runtime.queue.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || handlers::queue_drop_upload(&queue, &connections, &args))
        .await
        .map_err(|error| CommandError { code: "QUEUE_FAILED", message: error.to_string() })?;
    let accepted = outcome.reply.get("ok") == Some(&Value::Bool(true));
    let count = outcome.reply.get("count").and_then(Value::as_u64).unwrap_or(0);
    let reply = conclude(&runtime, outcome);
    if accepted {
        let was_running = runtime.engine.is_running();
        runtime.engine.start();
        let state = if was_running { "already running" } else { "started now" };
        shell::log(&app, LogLevel::Info, &format!("drop-upload: {count} job(s) queued \u{2014} worker was {state}"));
    }
    Ok(reply)
}

#[tauri::command]
pub fn queue_cancel(app: AppHandle, args: Vec<Value>) -> Result<Value, CommandError> {
    let runtime = runtime(&app)?;
    let job_id = args.first().and_then(Value::as_str).unwrap_or_default();
    Ok(serde_json::to_value(runtime.engine.cancel(job_id)).unwrap_or(Value::Null))
}

#[tauri::command]
pub fn queue_pause(app: AppHandle) -> Result<Value, CommandError> {
    runtime(&app)?.engine.pause();
    Ok(Value::Null)
}

#[tauri::command]
pub fn queue_resume(app: AppHandle) -> Result<Value, CommandError> {
    runtime(&app)?.engine.resume();
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_id_is_a_version_4_uuid() {
        let id = uuid_v4_text([0xff; 16]);
        assert_eq!(id, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        let random = new_job_id();
        assert_eq!(random.len(), 36);
        assert_eq!(random.as_bytes()[14], b'4');
        assert_ne!(random, new_job_id());
    }

    #[test]
    fn a_long_gap_between_ticks_means_the_pc_slept() {
        assert!(!slept_between(1_000, 1_800));
        assert!(!slept_between(1_000, 16_000));
        assert!(slept_between(1_000, 16_001));
    }
}
