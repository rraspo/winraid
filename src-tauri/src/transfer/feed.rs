//! What the transfer engine tells the renderer, coalesced
//! (`electron/transfer/renderer-feed.js` and the event forwarding of
//! `electron/transfer/app-engine.js`).
//!
//! A batch of small files changes job state thousands of times a second, and
//! every `queue:updated` message makes the mounted views ask for the whole
//! queue again. So job updates and progress ticks are gathered and sent at
//! most once per interval: the first change after a quiet spell goes out at
//! once, later ones wait for the interval to end, and only each job's latest
//! state is sent. A user action (a cancelled row) is sent at once, after
//! whatever is waiting, so it can never be overtaken by an older state.
//!
//! Payloads: `queue:updated` carries `{ "type": "updated", "job": <job> }`
//! per job (the job as [`Job`] serialises), `transfer:progress` carries
//! `{ jobId, percent, bytesTransferred, totalBytes }` per job.
//!
//! The feed starts no timer: the host calls [`RendererFeed::flush_due`]
//! every few tens of milliseconds while the app runs.

use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use serde_json::{json, Value};

use super::engine::EngineEvent;
use super::queue_data::{Job, JobStatus};
use super::Clock;

/// Event channel of job changes.
pub const QUEUE_UPDATED: &str = "queue:updated";
/// Event channel of progress ticks.
pub const TRANSFER_PROGRESS: &str = "transfer:progress";

/// Minimum time between two sends.
pub const FEED_INTERVAL_MS: i64 = 250;

/// One progress tick of a running job.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressTick {
    pub job_id: String,
    /// 0 to 100, rounded.
    pub percent: u32,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
}

/// Sends one event to the renderer.
pub type SendFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

#[derive(Default)]
struct Waiting {
    /// The latest state of each changed job, in the order each first changed
    /// since the last send.
    jobs: Vec<Job>,
    /// The latest tick of each job, in the order they arrived.
    ticks: Vec<ProgressTick>,
    /// When the last send happened; `None` before the first.
    last_flush_at: Option<i64>,
}

impl Waiting {
    fn is_empty(&self) -> bool {
        self.jobs.is_empty() && self.ticks.is_empty()
    }
}

pub struct RendererFeed {
    send: SendFn,
    clock: Arc<dyn Clock>,
    interval_ms: i64,
    waiting: Mutex<Waiting>,
    /// Held from taking what is waiting until it is sent, so two threads
    /// flushing never swap the order of their messages.
    send_order: Mutex<()>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl RendererFeed {
    pub fn new(send: SendFn, clock: Arc<dyn Clock>, interval_ms: i64) -> RendererFeed {
        RendererFeed { send, clock, interval_ms, waiting: Mutex::new(Waiting::default()), send_order: Mutex::new(()) }
    }

    /// A job's state changed. Replaces any state of the same job still
    /// waiting, and drops that job's waiting progress tick.
    pub fn job(&self, job: Job) {
        {
            let mut waiting = locked(&self.waiting);
            waiting.ticks.retain(|tick| tick.job_id != job.id);
            match waiting.jobs.iter_mut().find(|held| held.id == job.id) {
                Some(held) => *held = job,
                None => waiting.jobs.push(job),
            }
        }
        self.changed();
    }

    /// A progress tick for a running job; replaces the job's waiting tick.
    pub fn progress(&self, tick: ProgressTick) {
        {
            let mut waiting = locked(&self.waiting);
            match waiting.ticks.iter_mut().find(|held| held.job_id == tick.job_id) {
                Some(held) => *held = tick,
                None => waiting.ticks.push(tick),
            }
        }
        self.changed();
    }

    /// Sends `payload` on `channel` right away, after anything still waiting.
    pub fn now(&self, channel: &str, payload: Value) {
        let _order = locked(&self.send_order);
        let held = Self::take(&mut locked(&self.waiting), self.clock.now_ms());
        if let Some(held) = held {
            self.send_held(held);
        }
        (self.send)(channel, payload);
    }

    /// Sends what is waiting: each job's latest state as `queue:updated`
    /// (jobs in the order they first changed since the last send), then each
    /// job's latest tick as `transfer:progress` (in the order they arrived)
    /// except ticks of a job whose state in this same send is DONE, ERROR or
    /// PENDING, which the views would only ignore. Starts a new interval.
    pub fn flush(&self) {
        let _order = locked(&self.send_order);
        let held = {
            let mut waiting = locked(&self.waiting);
            waiting.last_flush_at = Some(self.clock.now_ms());
            Self::take(&mut waiting, self.clock.now_ms())
        };
        if let Some(held) = held {
            self.send_held(held);
        }
    }

    /// Sends what is waiting when the interval since the last send is over.
    pub fn flush_due(&self) {
        let due = {
            let waiting = locked(&self.waiting);
            !waiting.is_empty() && self.interval_over(&waiting)
        };
        if due {
            self.flush();
        }
    }

    fn interval_over(&self, waiting: &Waiting) -> bool {
        waiting.last_flush_at.is_none_or(|last| self.clock.now_ms() - last >= self.interval_ms)
    }

    /// A change after a quiet spell goes out at once; otherwise it waits for
    /// [`RendererFeed::flush_due`].
    fn changed(&self) {
        let due = self.interval_over(&locked(&self.waiting));
        if due {
            self.flush();
        }
    }

    /// Empties what is waiting, `None` when nothing was. A send always starts
    /// a new interval, so `now` leaves the interval alone when it sends only
    /// its own message but a flush of held items restarts it.
    fn take(waiting: &mut Waiting, now: i64) -> Option<(Vec<Job>, Vec<ProgressTick>)> {
        if waiting.is_empty() {
            return None;
        }
        waiting.last_flush_at = Some(now);
        Some((std::mem::take(&mut waiting.jobs), std::mem::take(&mut waiting.ticks)))
    }

    fn send_held(&self, (jobs, ticks): (Vec<Job>, Vec<ProgressTick>)) {
        for job in &jobs {
            (self.send)(QUEUE_UPDATED, json!({ "type": "updated", "job": job }));
        }
        // A tick for a job that has since finished or gone back to waiting
        // would only be ignored by the views.
        for tick in &ticks {
            let settled = jobs.iter().any(|job| {
                job.id == tick.job_id && matches!(job.status, JobStatus::Done | JobStatus::Error | JobStatus::Pending)
            });
            if !settled {
                (self.send)(TRANSFER_PROGRESS, serde_json::to_value(tick).unwrap_or(Value::Null));
            }
        }
    }
}

/// The engine listener that forwards events to the feed:
///
/// - started, done, skipped, conflict, failed, requeued: `feed.job(job)`;
/// - progress: `feed.progress(tick)`;
/// - a pending job taken out of the queue: `feed.now("queue:updated",
///   { type: "removed", jobId })`;
/// - a running job marked cancelled, or its transfer then ending:
///   `feed.now("queue:updated", { type: "updated", job })`.
pub fn forward_to_feed(feed: Arc<RendererFeed>) -> Arc<dyn Fn(&EngineEvent) + Send + Sync> {
    Arc::new(move |event| match event {
        EngineEvent::Started { job }
        | EngineEvent::Done { job, .. }
        | EngineEvent::Skipped { job }
        | EngineEvent::Conflict { job, .. }
        | EngineEvent::Failed { job, .. }
        | EngineEvent::Requeued { job } => feed.job(job.clone()),
        EngineEvent::Progress(tick) => feed.progress(tick.clone()),
        EngineEvent::CancelledRemoved { job_id } => feed.now(QUEUE_UPDATED, json!({ "type": "removed", "jobId": job_id })),
        EngineEvent::CancelledRunning { job, .. } | EngineEvent::CancelledAfterTransfer { job, .. } => {
            feed.now(QUEUE_UPDATED, json!({ "type": "updated", "job": job }));
        }
    })
}
