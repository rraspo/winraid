//! The shape of `queue.json`, from `electron/queue-data.js`.
//!
//! The file is shared with the Electron build while both exist, so the Rust
//! reader accepts everything today's JS writes (and the older bare-array
//! form) and the Rust writer produces what the JS reader accepts:
//!
//! ```json
//! { "jobs": [ { "id", "srcPath", "filename", "relPath", "size", "status",
//!               "progress", "errorMsg", "errorAt", "operation",
//!               "connectionId", "remoteDest", "retries", "createdAt",
//!               "targetRelPath"? } ],
//!   "lifetimeCompleted": 0,
//!   "cleared": [ { "srcPath", "connectionId", "clearedAt" } ] }
//! ```

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Upper bound on the persisted tombstone list; trimming keeps the newest.
pub const MAX_CLEARED_ENTRIES: usize = 5000;

/// A job's state in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum JobStatus {
    Pending,
    Transferring,
    Done,
    Error,
}

impl JobStatus {
    /// `PENDING`, `TRANSFERRING`, `DONE` or `ERROR`: what the renderer reads.
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Pending => "PENDING",
            JobStatus::Transferring => "TRANSFERRING",
            JobStatus::Done => "DONE",
            JobStatus::Error => "ERROR",
        }
    }
}

/// One queued transfer, serialised with the camelCase keys of the JS job.
/// A job read from a file that lacks an optional field gets its default
/// (empty string, `0`, `null`, operation `copy`); an entry without `id`,
/// `srcPath` or a known `status` is dropped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub src_path: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub rel_path: String,
    #[serde(default)]
    pub size: Option<u64>,
    pub status: JobStatus,
    /// 0 to 1.
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub error_msg: String,
    #[serde(default)]
    pub error_at: Option<i64>,
    #[serde(default = "default_operation")]
    pub operation: String,
    #[serde(default)]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub remote_dest: Option<String>,
    #[serde(default)]
    pub retries: u32,
    #[serde(default)]
    pub created_at: i64,
    /// The remote rel path the job resolved to; written only once set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
}

fn default_operation() -> String {
    "copy".to_string()
}

/// A DONE job `clear_done` removed, kept so a rescan still recognises the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearedEntry {
    pub src_path: String,
    pub connection_id: Option<String>,
    pub cleared_at: i64,
}

/// What `queue.json` holds once normalised.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueueData {
    pub jobs: Vec<Job>,
    pub lifetime_completed: u64,
    pub cleared: Vec<ClearedEntry>,
}

/// Mirrors `normalizeQueueData(raw)`:
///
/// - a bare array of jobs (the oldest format): the jobs, a lifetime counter
///   seeded with the number of DONE jobs, no tombstones;
/// - an object: `jobs` (a non-array is an empty list), `lifetimeCompleted`
///   (a non-number is 0) raised to at least the number of DONE jobs, `cleared`
///   normalised: a non-array is empty; an entry without a non-empty string
///   `srcPath` is dropped; a non-string `connectionId` becomes `null`; a
///   non-finite `clearedAt` becomes 0; more than [`MAX_CLEARED_ENTRIES`]
///   keeps the last ones;
/// - anything else (`null`, a string, a number): empty.
///
/// A job entry that is not an object with a string `id`, a string `srcPath`
/// and a known `status` is dropped rather than failing the load.
pub fn normalize_queue_data(_raw: &Value) -> QueueData {
    todo!("normalize_queue_data")
}

/// The JSON `queue.json` is written as: the object form above, jobs in queue
/// order.
pub fn queue_file_value(_data: &QueueData) -> Value {
    todo!("queue_file_value")
}
