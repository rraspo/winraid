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
use serde_json::{json, Value};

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
pub fn normalize_queue_data(raw: &Value) -> QueueData {
    match raw {
        Value::Array(entries) => {
            let jobs = read_jobs(entries);
            let lifetime_completed = count_done(&jobs);
            QueueData { jobs, lifetime_completed, cleared: Vec::new() }
        }
        Value::Object(object) => {
            let jobs = object.get("jobs").and_then(Value::as_array).map(|entries| read_jobs(entries)).unwrap_or_default();
            let stored = object.get("lifetimeCompleted").and_then(Value::as_f64).filter(|number| number.is_finite());
            // Never report fewer than the DONE jobs currently on disk.
            let lifetime_completed = (stored.unwrap_or(0.0).max(0.0) as u64).max(count_done(&jobs));
            let cleared = object.get("cleared").map(read_cleared).unwrap_or_default();
            QueueData { jobs, lifetime_completed, cleared }
        }
        _ => QueueData::default(),
    }
}

/// The JSON `queue.json` is written as: the object form above, jobs in queue
/// order.
pub fn queue_file_value(data: &QueueData) -> Value {
    json!({
        "jobs": data.jobs,
        "lifetimeCompleted": data.lifetime_completed,
        "cleared": data.cleared,
    })
}

fn count_done(jobs: &[Job]) -> u64 {
    jobs.iter().filter(|job| job.status == JobStatus::Done).count() as u64
}

fn read_jobs(entries: &[Value]) -> Vec<Job> {
    entries.iter().filter_map(read_job).collect()
}

/// One persisted job; an entry that is not an object with a string `id`, a
/// string `srcPath` and a known `status` is dropped. Every other field falls
/// back to its default, so a file a newer or older build wrote still loads.
fn read_job(entry: &Value) -> Option<Job> {
    let object = entry.as_object()?;
    let id = object.get("id")?.as_str()?.to_string();
    let src_path = object.get("srcPath")?.as_str()?.to_string();
    let status = match object.get("status")?.as_str()? {
        "PENDING" => JobStatus::Pending,
        "TRANSFERRING" => JobStatus::Transferring,
        "DONE" => JobStatus::Done,
        "ERROR" => JobStatus::Error,
        _ => return None,
    };
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    let whole = |key: &str| object.get(key).and_then(Value::as_f64).filter(|number| number.is_finite()).map(|number| number as i64);
    Some(Job {
        id,
        src_path,
        filename: text("filename").unwrap_or_default(),
        rel_path: text("relPath").unwrap_or_default(),
        size: whole("size").filter(|size| *size >= 0).map(|size| size as u64),
        status,
        progress: object.get("progress").and_then(Value::as_f64).unwrap_or(0.0),
        error_msg: text("errorMsg").unwrap_or_default(),
        error_at: whole("errorAt"),
        operation: text("operation").unwrap_or_else(default_operation),
        connection_id: text("connectionId"),
        remote_dest: text("remoteDest"),
        retries: whole("retries").and_then(|retries| u32::try_from(retries).ok()).unwrap_or(0),
        created_at: whole("createdAt").unwrap_or(0),
        target_rel_path: text("targetRelPath"),
    })
}

/// The tombstones: entries without a non-empty string `srcPath` are dropped,
/// the newest [`MAX_CLEARED_ENTRIES`] are kept.
fn read_cleared(raw: &Value) -> Vec<ClearedEntry> {
    let Some(entries) = raw.as_array() else { return Vec::new() };
    let mut cleared: Vec<ClearedEntry> = entries
        .iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            let src_path = object.get("srcPath")?.as_str().filter(|path| !path.is_empty())?.to_string();
            Some(ClearedEntry {
                src_path,
                connection_id: object.get("connectionId").and_then(Value::as_str).map(str::to_string),
                cleared_at: object
                    .get("clearedAt")
                    .and_then(Value::as_f64)
                    .filter(|number| number.is_finite())
                    .map(|number| number as i64)
                    .unwrap_or(0),
            })
        })
        .collect();
    if cleared.len() > MAX_CLEARED_ENTRIES {
        cleared.drain(..cleared.len() - MAX_CLEARED_ENTRIES);
    }
    cleared
}
