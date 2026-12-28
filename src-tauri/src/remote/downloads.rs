//! Downloads from the NAS as background jobs. Mirrors `electron/downloads.js`
//! and the `downloads:` handlers.
//!
//! A job is one user action (a file, a folder, or a selection) planned up
//! front, folders walked and sizes summed, so progress is a real fraction of
//! known totals; then files are transferred one at a time. `start` returns at
//! once; the renderer follows the job through snapshots and can cancel it,
//! which stops mid-file, removes the partial file and keeps finished ones.

use std::future::Future;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use super::path_guard::is_safe_local_segment;
use super::paths::base_name;
use super::sftp_helpers::backup_walk_remote;
use super::{is_valid_remote_path, js_truthy, unique_id, RemoteError, RemoteSession};

/// One file of a planned job.
struct PlannedFile {
    remote_path: String,
    local_path: PathBuf,
    size: u64,
    name: String,
}

async fn plan_files<S: RemoteSession>(session: &S, items: &[DownloadItem]) -> Result<Vec<PlannedFile>, RemoteError> {
    let mut files = Vec::new();
    for item in items {
        if item.is_dir {
            let walked = backup_walk_remote(session, &item.remote_path, &base_name(&item.remote_path)).await?;
            for file in walked {
                let segments: Vec<&str> = file.rel_path.split('/').collect();
                if !segments.iter().all(|segment| is_safe_local_segment(segment)) {
                    continue;
                }
                let mut local_path = item.local_path.clone();
                local_path.extend(segments);
                files.push(PlannedFile {
                    name: base_name(&file.remote_path),
                    remote_path: file.remote_path,
                    local_path,
                    size: file.size,
                });
            }
        } else {
            let attrs = session.stat(&item.remote_path).await?;
            files.push(PlannedFile {
                remote_path: item.remote_path.clone(),
                local_path: item.local_path.clone(),
                size: attrs.size.unwrap_or(0),
                name: base_name(&item.remote_path),
            });
        }
    }
    Ok(files)
}

struct Job {
    snapshot: DownloadSnapshot,
    cancel: Arc<AtomicBool>,
}

struct Shared<P> {
    provider: Arc<P>,
    jobs: Mutex<Vec<Job>>,
    on_update: SnapshotSink,
    on_finish: SnapshotSink,
    progress_interval: Duration,
}

impl<P: SessionProvider> Shared<P> {
    fn jobs(&self) -> std::sync::MutexGuard<'_, Vec<Job>> {
        self.jobs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Applies `change` to the job and publishes the result.
    fn update(&self, id: &str, change: impl FnOnce(&mut DownloadSnapshot)) {
        let snapshot = {
            let mut jobs = self.jobs();
            let Some(job) = jobs.iter_mut().find(|job| job.snapshot.id == id) else { return };
            change(&mut job.snapshot);
            job.snapshot.clone()
        };
        (self.on_update)(snapshot);
    }

    fn finish(&self, id: &str, state: DownloadState, error: Option<String>) {
        let mut final_snapshot = None;
        self.update(id, |snapshot| {
            snapshot.state = state;
            snapshot.error = error;
            snapshot.current_file = None;
            final_snapshot = Some(snapshot.clone());
        });
        if let Some(snapshot) = final_snapshot {
            (self.on_finish)(snapshot);
        }
    }

    async fn run(self: Arc<Self>, id: String, connection_id: String, items: Vec<DownloadItem>, cancel: Arc<AtomicBool>) {
        let canceled = || cancel.load(Ordering::SeqCst);
        let Some(session) = self.provider.session(&connection_id).await else {
            return self.finish(&id, DownloadState::Failed, Some("Connection unavailable".to_string()));
        };
        let files = match plan_files(&*session, &items).await {
            Ok(files) => files,
            Err(_) if canceled() => return self.finish(&id, DownloadState::Canceled, None),
            Err(error) => return self.finish(&id, DownloadState::Failed, Some(error.to_string())),
        };
        if canceled() {
            return self.finish(&id, DownloadState::Canceled, None);
        }
        self.update(&id, |snapshot| {
            snapshot.files_total = files.len();
            snapshot.bytes_total = files.iter().map(|file| file.size).sum();
            snapshot.state = DownloadState::Running;
        });

        let mut bytes_before = 0;
        for file in files {
            if canceled() {
                return self.finish(&id, DownloadState::Canceled, None);
            }
            self.update(&id, |snapshot| snapshot.current_file = Some(file.name.clone()));
            if let Some(parent) = file.local_path.parent() {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    return self.finish(&id, DownloadState::Failed, Some(error.to_string()));
                }
            }
            let mut last_published = Instant::now();
            let mut transferred_so_far = 0;
            let result = session
                .download(&file.remote_path, &file.local_path, &mut |transferred: u64| {
                    if canceled() {
                        return ControlFlow::Break(());
                    }
                    transferred_so_far = transferred;
                    if self.progress_interval.is_zero() || last_published.elapsed() >= self.progress_interval {
                        last_published = Instant::now();
                        self.provider.touch(&connection_id);
                        self.update(&id, |snapshot| snapshot.bytes_done = bytes_before + transferred);
                    } else if let Some(job) = self.jobs().iter_mut().find(|job| job.snapshot.id == id) {
                        job.snapshot.bytes_done = bytes_before + transferred;
                    }
                    ControlFlow::Continue(())
                })
                .await;
            if let Err(error) = result {
                let _ = std::fs::remove_file(&file.local_path);
                return if canceled() {
                    self.finish(&id, DownloadState::Canceled, None)
                } else {
                    self.finish(&id, DownloadState::Failed, Some(error.message))
                };
            }
            bytes_before += transferred_so_far;
            let done_bytes = bytes_before;
            if let Some(job) = self.jobs().iter_mut().find(|job| job.snapshot.id == id) {
                job.snapshot.files_done += 1;
                job.snapshot.bytes_done = done_bytes;
            }
        }
        self.finish(&id, DownloadState::Done, None);
    }
}

/// A job's lifecycle: `preparing -> running -> done | failed | canceled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadState {
    Preparing,
    Running,
    Done,
    Failed,
    Canceled,
}

impl DownloadState {
    /// True for `done`, `failed` and `canceled`.
    pub fn is_finished(self) -> bool {
        matches!(self, DownloadState::Done | DownloadState::Failed | DownloadState::Canceled)
    }
}

/// What the renderer sees of a job (`downloads:update`, `downloads:list`):
/// `{ id, connectionId, label, destination, state, filesDone, filesTotal,
/// bytesDone, bytesTotal, currentFile, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadSnapshot {
    pub id: String,
    pub connection_id: String,
    pub label: String,
    pub destination: String,
    pub state: DownloadState,
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The file being transferred; null before the first and once finished.
    pub current_file: Option<String>,
    pub error: Option<String>,
}

/// One selected entry: a file lands at `local_path`; a folder lands under
/// `local_path/<folder name>`, as the save dialog's "choose a folder" means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadItem {
    pub remote_path: String,
    pub local_path: PathBuf,
    pub is_dir: bool,
}

/// A job's label (`start`): the last segment of the one item's remote path,
/// or `"N items"`.
pub fn download_label(items: &[DownloadItem]) -> String {
    match items {
        [only] => base_name(&only.remote_path),
        _ => format!("{} items", items.len()),
    }
}

/// A checked `downloads:start` request: connection id, items, destination.
pub type DownloadRequest = (String, Vec<DownloadItem>, String);

/// Checks `downloads:start`'s arguments as the handler does, in this order:
/// `"Invalid connectionId"` (not a non-blank string), `"Nothing to download"`
/// (not a non-empty array), then per item `"Invalid remote path"` (fails
/// `validate_remote_path`) and `"Invalid local path"` (not a non-empty
/// string), then `"Invalid destination"` (not a non-empty string). `isDir` is
/// read truthily (missing is false).
pub fn parse_download_request(
    connection_id: &Value,
    items: &Value,
    destination: &Value,
) -> Result<DownloadRequest, String> {
    let connection_id = match connection_id.as_str() {
        Some(id) if !id.trim().is_empty() => id.to_string(),
        _ => return Err("Invalid connectionId".to_string()),
    };
    let list = items.as_array().filter(|list| !list.is_empty()).ok_or_else(|| "Nothing to download".to_string())?;
    let mut parsed = Vec::with_capacity(list.len());
    for item in list {
        let remote_path = item.get("remotePath").and_then(Value::as_str).filter(|path| is_valid_remote_path(path));
        let Some(remote_path) = remote_path else { return Err("Invalid remote path".to_string()) };
        let local_path = item.get("localPath").and_then(Value::as_str).filter(|path| !path.is_empty());
        let Some(local_path) = local_path else { return Err("Invalid local path".to_string()) };
        parsed.push(DownloadItem {
            remote_path: remote_path.to_string(),
            local_path: PathBuf::from(local_path),
            is_dir: js_truthy(item.get("isDir")),
        });
    }
    let destination = match destination.as_str() {
        Some(text) if !text.is_empty() => text.to_string(),
        _ => return Err("Invalid destination".to_string()),
    };
    Ok((connection_id, parsed, destination))
}

/// Where downloads get their sessions: the browse pool in production.
pub trait SessionProvider: Send + Sync + 'static {
    type Session: RemoteSession + 'static;

    /// The pooled session for a connection, or `None` when it cannot be had.
    fn session(&self, connection_id: &str) -> impl Future<Output = Option<Arc<Self::Session>>> + Send;

    /// Keeps the pooled session alive; the pool closes a session 30 s after
    /// its last touch, which would cut a long transfer off.
    fn touch(&self, connection_id: &str);
}

/// Receives each snapshot (`onUpdate`) or each finished job (`onFinish`).
pub type SnapshotSink = Arc<dyn Fn(DownloadSnapshot) + Send + Sync>;

/// Runs download jobs on the tokio runtime it is created in.
///
/// Per job:
///
/// 1. A `preparing` snapshot is published at `start`.
/// 2. The session comes from the provider; none fails the job with
///    `"Connection unavailable"`.
/// 3. The plan: a file is `stat`ed for its size; a folder is walked
///    ([`crate::remote::sftp_helpers::backup_walk_remote`] with the folder's
///    name as the relative base) and each file mapped under
///    `local_path/<folder>/<relative path>`. A walked file whose relative path
///    has a segment failing
///    [`crate::remote::path_guard::is_safe_local_segment`] is left out of the
///    plan (and the totals), so no remote name can place a file outside the
///    chosen folder. A plan failure fails the job with its message.
/// 4. A `running` snapshot carries `filesTotal` and `bytesTotal` before the
///    first byte. Then per file: `currentFile` set and published, local
///    parent folders created, the file downloaded; progress updates
///    `bytesDone` and, at most once per `progress_interval` (every step when
///    zero), touches the connection and publishes.
/// 5. A failed transfer removes the partial file and fails the job with the
///    session's message. `cancel` makes the in-flight transfer stop at its
///    next progress step: the partial file is removed, finished files are
///    kept, nothing further starts, and the job ends `canceled`.
/// 6. Finishing sets the state, clears `currentFile`, publishes, then calls
///    `on_finish` with the final snapshot.
pub struct DownloadManager<P: SessionProvider> {
    shared: Arc<Shared<P>>,
    runtime: tokio::runtime::Handle,
}

impl<P: SessionProvider> DownloadManager<P> {
    /// A manager with no jobs. `progress_interval` throttles progress
    /// snapshots (100 ms in production).
    pub fn new(
        provider: Arc<P>,
        on_update: SnapshotSink,
        on_finish: SnapshotSink,
        progress_interval: Duration,
    ) -> DownloadManager<P> {
        DownloadManager {
            shared: Arc::new(Shared { provider, jobs: Mutex::new(Vec::new()), on_update, on_finish, progress_interval }),
            runtime: tokio::runtime::Handle::current(),
        }
    }

    /// Starts a job in the background and returns its id at once (a fresh
    /// unique id per job).
    pub fn start(&self, connection_id: &str, items: Vec<DownloadItem>, destination: &str) -> String {
        let id = unique_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let snapshot = DownloadSnapshot {
            id: id.clone(),
            connection_id: connection_id.to_string(),
            label: download_label(&items),
            destination: destination.to_string(),
            state: DownloadState::Preparing,
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            current_file: None,
            error: None,
        };
        self.shared.jobs().push(Job { snapshot: snapshot.clone(), cancel: cancel.clone() });
        (self.shared.on_update)(snapshot);
        let shared = self.shared.clone();
        self.runtime.spawn(shared.run(id.clone(), connection_id.to_string(), items, cancel));
        id
    }

    /// Asks a running job to stop. False for an unknown or finished job.
    pub fn cancel(&self, id: &str) -> bool {
        let jobs = self.shared.jobs();
        match jobs.iter().find(|job| job.snapshot.id == id) {
            Some(job) if !job.snapshot.state.is_finished() => {
                job.cancel.store(true, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }

    /// Every known job's snapshot, finished ones included, in start order.
    pub fn list(&self) -> Vec<DownloadSnapshot> {
        self.shared.jobs().iter().map(|job| job.snapshot.clone()).collect()
    }

    /// Forgets a finished job. False for an unknown or unfinished job.
    pub fn dismiss(&self, id: &str) -> bool {
        let mut jobs = self.shared.jobs();
        match jobs.iter().position(|job| job.snapshot.id == id) {
            Some(index) if jobs[index].snapshot.state.is_finished() => {
                jobs.remove(index);
                true
            }
            _ => false,
        }
    }
}
