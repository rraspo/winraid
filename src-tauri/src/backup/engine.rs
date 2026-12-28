//! The backup run. Ports the body of the `backup:run` handler and
//! `backup:cancel`.
//!
//! A run, in order:
//!
//! 1. The request is validated with [`super::plan::parse_backup_request`]; a
//!    refusal returns [`BackupOutcome::Refused`] and touches nothing.
//! 2. The connector opens a session. [`ConnectFailure::NotConfigured`] is
//!    `No active SFTP connection configured.`, [`ConnectFailure::KeyRead`]
//!    keeps its own message, and [`ConnectFailure::Failed`] becomes
//!    `SSH connection failed: <message>` (logged as an error).
//! 3. For each source, in order, until cancelled: the source is walked with
//!    [`crate::remote::sftp_helpers::backup_walk_remote`] (base name
//!    [`super::plan::source_base_name`]). A walk that fails (missing folder,
//!    permission denied, deeper than 50 levels) records
//!    `{ source, error: <message> }`, emits `{ file: null, stats }` and moves
//!    on to the next source; nothing of that source is downloaded.
//! 4. For each file of the walk, until cancelled, in walk order:
//!    - the local path comes from [`super::plan::local_path_for`]; a refusal
//!      records `{ file: <relPath>, error: "Path outside destination ..." }`
//!      and emits no event;
//!    - a local copy that is up to date ([`super::plan::is_up_to_date`])
//!      counts as skipped and emits `status: skipped`;
//!    - otherwise the parent folders are created (the destination itself need
//!      not exist yet), the file is downloaded, and its local modification
//!      time is set to the remote's (best effort). Success counts the file,
//!      adds the size the remote listed to `bytes` and emits `status: done`;
//!      a failure of any step records `{ file: <relPath>, error: <message> }`,
//!      emits `status: error` and goes on with the next file.
//! 5. When the sources are done, `totalBytes` is the recursive size of the
//!    destination folder (unreadable entries ignored, a missing folder is 0),
//!    a final `{ file: null, stats }` is emitted and the run returns
//!    `{ ok: true, stats }`, also when it was cancelled.
//!
//! Logging: `Backup started - <n> source(s) -> <destination>` at info; a
//! source that cannot be walked and a file that fails each at error, naming
//! the source or file and the message; a refused name at warn;
//! `Backup complete - <n> downloaded, <n> skipped, <n> error(s)` at info.
//!
//! Cancel (`cancel`, or a newer run superseding this one):
//!
//! - Stops the run before its next source and its next file.
//! - Interrupts a download in flight at once, even when the connection has
//!   stalled and no progress is arriving: the run does not wait for it. That
//!   file is recorded as an error with `status: error`, and its partial local
//!   file is removed.
//! - Belongs to the run that is current when it is called: a superseded run
//!   that ends later must not clear the newer run's cancel handle.
//! - Is logged as `Backup cancelled - <n> downloaded, <n> skipped, <n>
//!   error(s)`; a finished run logs `Backup complete - ...` with the same
//!   counts.

use std::fs;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::watch;

use crate::desktop::logger::LogLevel;
use crate::remote::sftp_helpers::{backup_walk_remote, WalkedFile};
use crate::remote::RemoteSession;
use crate::watcher::service::LogFn;

use super::plan::{
    is_up_to_date, local_path_for, parse_backup_request, source_base_name, BackupError, BackupOutcome, BackupProgress,
    BackupRequest, BackupStats, FileStatus, LocalFileState,
};

/// The error recorded for the file a cancel interrupted.
const CANCELLED_MESSAGE: &str = "Cancelled";

/// Why no session could be had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectFailure {
    /// No SFTP connection with that id is configured.
    NotConfigured,
    /// The private key could not be read; the message is shown as is.
    KeyRead(String),
    /// The connection or SFTP start failed; the message is the transport's.
    Failed(String),
}

/// Opens the session a backup run uses: its own connection, not the browse
/// pool's, as the Electron build does.
pub trait BackupConnector: Send + Sync + 'static {
    type Session: RemoteSession + 'static;

    fn connect(
        &self,
        connection_id: &str,
    ) -> impl Future<Output = Result<Arc<Self::Session>, ConnectFailure>> + Send;
}

/// Receives every `backup:progress` event.
pub type ProgressSink = Arc<dyn Fn(BackupProgress) + Send + Sync>;

/// Runs backups, one at a time: starting a run cancels the one in flight.
pub struct BackupEngine<C: BackupConnector> {
    connector: Arc<C>,
    sink: ProgressSink,
    home: PathBuf,
    log: LogFn,
    /// The run in flight, if any.
    current: Mutex<Option<Arc<RunHandle>>>,
    next_run_id: AtomicU64,
}

/// One run's cancel switch. The flag can be waited on, so a download that has
/// stopped delivering is dropped the moment it is set.
struct RunHandle {
    id: u64,
    cancel: watch::Sender<bool>,
}

impl RunHandle {
    fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    fn set_cancelled(&self) {
        self.cancel.send_replace(true);
    }

    async fn cancelled(&self) {
        let mut receiver = self.cancel.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

impl<C: BackupConnector> BackupEngine<C> {
    /// `home` is the folder a destination must lie strictly inside.
    pub fn new(connector: Arc<C>, sink: ProgressSink, home: PathBuf, log: LogFn) -> BackupEngine<C> {
        BackupEngine { connector, sink, home, log, current: Mutex::new(None), next_run_id: AtomicU64::new(0) }
    }

    fn log(&self, level: LogLevel, message: &str) {
        (self.log)(level, message);
    }

    fn report(&self, file: Option<&str>, status: Option<FileStatus>, stats: &BackupStats) {
        (self.sink)(BackupProgress { file: file.map(str::to_string), status, stats: stats.clone() });
    }

    fn current(&self) -> std::sync::MutexGuard<'_, Option<Arc<RunHandle>>> {
        self.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Makes a new run the current one, cancelling the one it supersedes.
    fn begin_run(&self) -> Arc<RunHandle> {
        let run = Arc::new(RunHandle { id: self.next_run_id.fetch_add(1, Ordering::Relaxed), cancel: watch::channel(false).0 });
        if let Some(superseded) = self.current().replace(run.clone()) {
            superseded.set_cancelled();
        }
        run
    }

    /// Clears the current run unless a newer one has taken its place.
    fn end_run(&self, run: &RunHandle) {
        let mut current = self.current();
        if current.as_ref().is_some_and(|active| active.id == run.id) {
            *current = None;
        }
    }

    /// Runs the backup described by the renderer's `config`
    /// (`{ sources, localDest, connectionId }`) to its end.
    pub async fn run(&self, config: &Value) -> BackupOutcome {
        let request = match parse_backup_request(config, &self.home) {
            Ok(request) => request,
            Err(refusal) => return BackupOutcome::Refused(refusal),
        };
        let run = self.begin_run();
        let outcome = self.execute(&request, &run).await;
        self.end_run(&run);
        outcome
    }

    /// Cancels the run in flight (`backup:cancel`); a no-op when none runs.
    pub fn cancel(&self) {
        let running = self.current().clone();
        if let Some(run) = running {
            run.set_cancelled();
        }
    }

    async fn execute(&self, request: &BackupRequest, run: &RunHandle) -> BackupOutcome {
        let session = match self.connector.connect(&request.connection_id).await {
            Ok(session) => session,
            Err(ConnectFailure::NotConfigured) => {
                return BackupOutcome::Refused("No active SFTP connection configured.".to_string());
            }
            Err(ConnectFailure::KeyRead(message)) => return BackupOutcome::Refused(message),
            Err(ConnectFailure::Failed(message)) => {
                self.log(LogLevel::Error, &format!("Backup: SSH connection failed - {message}"));
                return BackupOutcome::Refused(format!("SSH connection failed: {message}"));
            }
        };
        self.log(
            LogLevel::Info,
            &format!("Backup started - {} source(s) -> {}", request.sources.len(), request.local_dest.display()),
        );

        let mut stats = BackupStats::default();
        for source in &request.sources {
            if run.is_cancelled() {
                break;
            }
            let base_name = source_base_name(source);
            let files = match backup_walk_remote(&*session, source, &base_name).await {
                Ok(files) => files,
                Err(error) => {
                    self.log(LogLevel::Error, &format!("Backup: failed to walk {source} - {error}"));
                    stats.errors.push(BackupError { source: Some(source.clone()), file: None, error: error.to_string() });
                    self.report(None, None, &stats);
                    continue;
                }
            };
            for file in &files {
                if run.is_cancelled() {
                    break;
                }
                self.transfer_file(&*session, run, &request.local_dest, file, &mut stats).await;
            }
        }

        let destination = request.local_dest.clone();
        stats.total_bytes = tokio::task::spawn_blocking(move || folder_size(&destination)).await.unwrap_or(0);
        self.report(None, None, &stats);
        let counts = format!("{} downloaded, {} skipped, {} error(s)", stats.files, stats.skipped, stats.errors.len());
        if run.is_cancelled() {
            self.log(LogLevel::Warn, &format!("Backup cancelled - {counts}"));
        } else {
            self.log(LogLevel::Info, &format!("Backup complete - {counts}"));
        }
        BackupOutcome::Finished(stats)
    }

    /// One file: refused, skipped as up to date, downloaded or failed, counted
    /// in `stats` and reported.
    async fn transfer_file<S: RemoteSession>(
        &self,
        session: &S,
        run: &RunHandle,
        local_dest: &Path,
        file: &WalkedFile,
        stats: &mut BackupStats,
    ) {
        let relative = &file.rel_path;
        let local_path = match local_path_for(local_dest, relative) {
            Ok(path) => path,
            Err(refusal) => {
                self.log(LogLevel::Warn, &format!("Backup: blocked path traversal attempt: {relative}"));
                stats.errors.push(BackupError { source: None, file: Some(relative.clone()), error: refusal });
                return;
            }
        };
        if is_up_to_date(local_file_state(&local_path), file.size, file.mtime) {
            stats.skipped += 1;
            self.report(Some(relative), Some(FileStatus::Skipped), stats);
            return;
        }
        match self.download(session, run, file, &local_path).await {
            Ok(()) => {
                stats.files += 1;
                stats.bytes += file.size;
                self.report(Some(relative), Some(FileStatus::Done), stats);
            }
            Err(message) => {
                self.log(LogLevel::Error, &format!("Backup: failed to download {relative} - {message}"));
                stats.errors.push(BackupError { source: None, file: Some(relative.clone()), error: message });
                self.report(Some(relative), Some(FileStatus::Error), stats);
            }
        }
    }

    /// Downloads one file, interruptible by a cancel even when the connection
    /// has stalled. A failed or interrupted download leaves no partial file.
    async fn download<S: RemoteSession>(
        &self,
        session: &S,
        run: &RunHandle,
        file: &WalkedFile,
        local_path: &Path,
    ) -> Result<(), String> {
        if let Some(parent) = local_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut on_progress = |_written: u64| {
            if run.is_cancelled() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let transfer = session.download(&file.remote_path, local_path, &mut on_progress);
        let result = tokio::select! {
            result = transfer => result.map_err(|error| error.message),
            () = run.cancelled() => Err(CANCELLED_MESSAGE.to_string()),
        };
        if let Err(message) = result {
            let _ = fs::remove_file(local_path);
            return Err(message);
        }
        keep_remote_time(local_path, file.mtime);
        Ok(())
    }
}

/// Size and whole-second modification time of the local copy of a file, if
/// there is one.
fn local_file_state(path: &Path) -> Option<LocalFileState> {
    let metadata = fs::metadata(path).ok().filter(fs::Metadata::is_file)?;
    let modified = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(LocalFileState { size: metadata.len(), mtime_secs: modified.as_secs() })
}

/// Gives the downloaded file the remote's modification time, so the next run
/// finds it up to date. Best effort: a copy that keeps its download time is
/// merely fetched again.
fn keep_remote_time(path: &Path, remote_mtime_secs: u64) {
    if remote_mtime_secs == 0 {
        return;
    }
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(remote_mtime_secs));
    }
}

/// The size of every file under `path`; unreadable entries count for nothing
/// and a missing folder is 0.
fn folder_size(path: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else { continue };
        for entry in entries.flatten() {
            let Ok(metadata) = entry.metadata() else { continue };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else {
                total += metadata.len();
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_size_adds_every_file_below_and_counts_a_missing_folder_as_nothing() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("a").join("b")).unwrap();
        fs::write(root.path().join("one.bin"), vec![0u8; 10]).unwrap();
        fs::write(root.path().join("a").join("two.bin"), vec![0u8; 20]).unwrap();
        fs::write(root.path().join("a").join("b").join("three.bin"), vec![0u8; 30]).unwrap();
        assert_eq!(folder_size(root.path()), 60);
        assert_eq!(folder_size(&root.path().join("missing")), 0);
    }

    #[test]
    fn a_local_copy_reports_its_size_and_whole_second_time_but_a_folder_or_nothing_does_not() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("copy.bin");
        fs::write(&file, vec![0u8; 7]).unwrap();
        keep_remote_time(&file, 1_700_000_000);
        assert_eq!(local_file_state(&file), Some(LocalFileState { size: 7, mtime_secs: 1_700_000_000 }));
        assert_eq!(local_file_state(root.path()), None);
        assert_eq!(local_file_state(&root.path().join("missing")), None);
    }

    #[test]
    fn a_remote_time_of_zero_leaves_the_local_time_alone() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("copy.bin");
        fs::write(&file, b"x").unwrap();
        let before = local_file_state(&file).unwrap();
        keep_remote_time(&file, 0);
        assert_eq!(local_file_state(&file), Some(before));
    }
}
