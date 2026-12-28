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

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::remote::RemoteSession;
use crate::watcher::service::LogFn;

use super::plan::{BackupOutcome, BackupProgress};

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
//
// The fields below are what the engine needs; the cancel handle of the run in
// flight is added alongside them.
#[allow(dead_code)]
pub struct BackupEngine<C: BackupConnector> {
    connector: Arc<C>,
    sink: ProgressSink,
    home: PathBuf,
    log: LogFn,
}

impl<C: BackupConnector> BackupEngine<C> {
    /// `home` is the folder a destination must lie strictly inside.
    pub fn new(connector: Arc<C>, sink: ProgressSink, home: PathBuf, log: LogFn) -> BackupEngine<C> {
        BackupEngine { connector, sink, home, log }
    }

    /// Runs the backup described by the renderer's `config`
    /// (`{ sources, localDest, connectionId }`) to its end.
    pub async fn run(&self, _config: &Value) -> BackupOutcome {
        todo!("validate, connect, walk, download, report")
    }

    /// Cancels the run in flight (`backup:cancel`); a no-op when none runs.
    pub fn cancel(&self) {
        todo!("cancel the current run")
    }
}
