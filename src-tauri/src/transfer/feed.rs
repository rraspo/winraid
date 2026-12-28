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

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use super::engine::EngineEvent;
use super::queue_data::Job;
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

pub struct RendererFeed {
    _private: (),
}

impl RendererFeed {
    pub fn new(_send: SendFn, _clock: Arc<dyn Clock>, _interval_ms: i64) -> RendererFeed {
        todo!("RendererFeed::new")
    }

    /// A job's state changed. Replaces any state of the same job still
    /// waiting, and drops that job's waiting progress tick.
    pub fn job(&self, _job: Job) {
        todo!("RendererFeed::job")
    }

    /// A progress tick for a running job; replaces the job's waiting tick.
    pub fn progress(&self, _tick: ProgressTick) {
        todo!("RendererFeed::progress")
    }

    /// Sends `payload` on `channel` right away, after anything still waiting.
    pub fn now(&self, _channel: &str, _payload: Value) {
        todo!("RendererFeed::now")
    }

    /// Sends what is waiting: each job's latest state as `queue:updated`
    /// (jobs in the order they first changed since the last send), then each
    /// job's latest tick as `transfer:progress` (in the order they arrived)
    /// except ticks of a job whose state in this same send is DONE, ERROR or
    /// PENDING, which the views would only ignore. Starts a new interval.
    pub fn flush(&self) {
        todo!("RendererFeed::flush")
    }

    /// Sends what is waiting when the interval since the last send is over.
    pub fn flush_due(&self) {
        todo!("RendererFeed::flush_due")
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
pub fn forward_to_feed(_feed: Arc<RendererFeed>) -> Arc<dyn Fn(&EngineEvent) + Send + Sync> {
    todo!("forward_to_feed")
}
