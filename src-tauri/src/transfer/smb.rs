//! The SMB backend (`electron/backends/smb.js`): a copy to a UNC path
//! through `std::fs`, after authenticating the share with `net use`.

use std::path::PathBuf;
use std::sync::Arc;

use super::backend::{Backend, ProgressFn, TransferOptions, TransferOutcome};
use super::errors::TransferError;
use super::queue_data::Job;
use super::LogFn;

/// The settings of an `smb` connection record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbTarget {
    pub host: String,
    pub share: String,
    /// Empty: no authentication, the OS session's own credentials apply.
    pub username: String,
    pub password: String,
    /// The path under the share the connection writes to (`remotePath`).
    pub remote_path: String,
}

impl SmbTarget {
    /// Reads the `smb` block of a connection record; `None` unless it has a
    /// host and a share.
    pub fn from_connection(_connection: &serde_json::Value) -> Option<SmbTarget> {
        todo!("SmbTarget::from_connection")
    }
}

/// `\\host\share`.
pub fn unc_share(_host: &str, _share: &str) -> String {
    todo!("unc_share")
}

/// `win32.join(uncShare, win32.join(remoteBase, rel))` with the slashes of
/// `rel` turned into backslashes: `\\nas.local\media` + `/inbox` +
/// `show/a.mkv` is `\\nas.local\media\inbox\show\a.mkv`.
pub fn destination_path(_unc_share: &str, _remote_base: &str, _rel_path: &str) -> String {
    todo!("destination_path")
}

/// Authenticates a share (`net use \\host\share /user:<user> <password>
/// /persistent:no`, no shell, an 8 s timeout). Windows caches the session, so
/// repeating the call is harmless.
pub trait ShareAuth: Send + Sync {
    /// A failure is logged by the backend and does not stop the copy: the
    /// file operation that follows fails with the real error. Exit status 0
    /// logs `SMB authenticated to <share>`; stderr `System error 85` (already
    /// connected) is success; any other stderr is logged as a warning
    /// `net use warning: <stderr>`. Failing to start the command is an error.
    fn net_use(&self, unc_share: &str, username: &str, password: &str) -> Result<(), TransferError>;
}

/// The real `net use`.
pub struct NetUse;

impl ShareAuth for NetUse {
    fn net_use(&self, _unc_share: &str, _username: &str, _password: &str) -> Result<(), TransferError> {
        todo!("NetUse::net_use")
    }
}

/// Where the share's root is on this machine.
#[derive(Debug, Clone)]
pub enum ShareRoot {
    /// The UNC path `\\host\share`.
    Unc,
    /// A local folder standing in for the share (tests): the UNC prefix is
    /// replaced by it.
    Directory(PathBuf),
}

/// A copy to an SMB share.
///
/// Behaviour (all of [`Backend`]'s contract plus):
///
/// - With a `username`, the share is authenticated once per job through
///   [`ShareAuth`] before anything else; without one it is not.
/// - The source is stat'ed first; a missing one fails with code `ENOENT`
///   (`Source file not found` once the engine maps it).
/// - The copy streams the file and reports progress; the destination folder
///   chain is created.
/// - The destination's access and modification times are set from the
///   source's; a failure is logged as `SMB utimes failed for <path>: <why>`
///   and does not fail the job.
/// - Aborting the signal stops the copy and fails with
///   [`TransferError::aborted`].
pub struct SmbBackend {
    target: SmbTarget,
    auth: Arc<dyn ShareAuth>,
    root: ShareRoot,
    log: LogFn,
}

impl SmbBackend {
    pub fn new(target: SmbTarget, auth: Arc<dyn ShareAuth>, root: ShareRoot, log: LogFn) -> SmbBackend {
        SmbBackend { target, auth, root, log }
    }
}

impl Backend for SmbBackend {
    async fn transfer(
        &self,
        _job: &Job,
        _on_progress: ProgressFn<'_>,
        _options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        let _ = (&self.target, &self.auth, &self.root, &self.log);
        todo!("SmbBackend::transfer")
    }
}
