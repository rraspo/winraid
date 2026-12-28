//! The one seam between the remote operations and the network: an SFTP
//! session plus SSH exec on the same connection, as the Electron build gets
//! from a pooled ssh2 `Client` and its `SFTPWrapper`.
//!
//! Every operation in [`crate::remote`] that touches the NAS is generic over
//! [`RemoteSession`], so it runs unchanged against the real russh session and
//! against the in-memory fake the acceptance tests use. Implementations must
//! not interpret paths: they pass them to the server exactly as given.

use std::future::Future;
use std::ops::ControlFlow;
use std::path::Path;

/// File-type mask of a POSIX `st_mode` (`0o170000`).
pub const S_IFMT: u32 = 0o170000;
/// Directory type bits of a POSIX `st_mode` (`0o040000`).
pub const S_IFDIR: u32 = 0o040000;
/// Regular-file type bits of a POSIX `st_mode` (`0o100000`).
pub const S_IFREG: u32 = 0o100000;
/// Symlink type bits of a POSIX `st_mode` (`0o120000`).
pub const S_IFLNK: u32 = 0o120000;

/// Why a session call failed. The SFTP status codes the JS code branches on
/// map to their own kinds (ssh2's `code` 2, 3 and 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionErrorKind {
    /// SFTP status 2: the path does not exist.
    NoSuchFile,
    /// SFTP status 3: the server refused the operation.
    PermissionDenied,
    /// SFTP status 4: the generic failure (a rename across devices, a mkdir
    /// over an existing path, an rmdir of a non-empty folder).
    Failure,
    /// The connection has no SSH exec at all (the pool holds no client), as
    /// `client == null` is in the JS code.
    ExecUnavailable,
    /// The server refused to open an exec channel (a restricted or
    /// internal-sftp shell), as a thrown `client.exec` error is in the JS.
    ExecRefused,
    /// The channel or the connection dropped mid-operation (a stream `error`
    /// event, a disconnect during a transfer).
    ChannelLost,
    /// The caller asked the operation to stop (a progress callback returned
    /// [`ControlFlow::Break`]).
    Canceled,
    /// Anything else, carried by its message.
    Other,
}

/// A failed session call: its kind and the server's or transport's message,
/// which is what the renderer is shown (`err.message` in the JS code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    pub kind: SessionErrorKind,
    pub message: String,
}

impl SessionError {
    pub fn new(kind: SessionErrorKind, message: impl Into<String>) -> SessionError {
        SessionError { kind, message: message.into() }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

/// SFTP attributes of one path, each optional as the protocol makes them.
/// Times are whole seconds since the epoch, as SFTP v3 reports them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileAttrs {
    pub mode: Option<u32>,
    pub size: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub atime: Option<u64>,
    pub mtime: Option<u64>,
}

/// One entry of an SFTP directory read: ssh2's `{ filename, attrs }`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirItem {
    pub filename: String,
    pub attrs: FileAttrs,
}

/// What an exec'd command left behind. `code` is the exit status; a command
/// killed by a signal reports `-1`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Progress callback of [`RemoteSession::download`]: receives the bytes of the
/// current file written so far; returning `Break` stops the transfer.
pub type ProgressFn<'a> = &'a mut (dyn FnMut(u64) -> ControlFlow<()> + Send);
/// Stdout callback of [`RemoteSession::exec_streamed`]: receives each chunk
/// as it arrives; returning `Break` closes the channel.
pub type ChunkFn<'a> = &'a mut (dyn FnMut(&[u8]) -> ControlFlow<()> + Send);
/// Batch callback of [`RemoteSession::read_dir_batched`]: receives each
/// `READDIR` reply as it arrives; returning `Break` closes the handle.
pub type BatchFn<'a> = &'a mut (dyn FnMut(Vec<DirItem>) -> ControlFlow<()> + Send);

/// An SFTP session plus SSH exec on one connection.
///
/// Contract every implementation keeps:
///
/// - Paths are passed through untouched; nothing is joined, normalised or
///   quoted here. Quoting a command is the caller's job ([`crate::remote::shell_quote`]).
/// - Errors carry the server's message and the [`SessionErrorKind`] of the
///   SFTP status when there is one.
/// - `exec` on a connection without SSH exec fails with
///   [`SessionErrorKind::ExecUnavailable`]; a refused channel fails with
///   [`SessionErrorKind::ExecRefused`]; a command that runs and exits non-zero
///   is `Ok` with its code.
/// - The streaming calls deliver data as it arrives and stop pulling from the
///   server as soon as a callback returns `Break`.
pub trait RemoteSession: Send + Sync {
    /// Runs `command` through the user's shell and collects all output.
    fn exec(&self, command: &str) -> impl Future<Output = Result<ExecOutput, SessionError>> + Send;

    /// Runs `command`, handing stdout to `on_stdout` chunk by chunk as it
    /// arrives (stderr is drained and dropped). Resolves to the exit code; a
    /// `Break` from the callback closes the channel and resolves to the code
    /// the server reported, or `-1`.
    fn exec_streamed(
        &self,
        command: &str,
        on_stdout: ChunkFn<'_>,
    ) -> impl Future<Output = Result<i32, SessionError>> + Send;

    /// `sftp.stat`: follows symlinks.
    fn stat(&self, path: &str) -> impl Future<Output = Result<FileAttrs, SessionError>> + Send;

    /// `sftp.readdir`: every entry of `path` (without `.` and `..`), in server
    /// order.
    fn read_dir(&self, path: &str) -> impl Future<Output = Result<Vec<DirItem>, SessionError>> + Send;

    /// The same read, one `READDIR` reply at a time: `on_batch` gets each
    /// batch as the server sends it and the handle is closed as soon as it
    /// returns `Break`, so a caller that has enough never pulls the rest.
    fn read_dir_batched(
        &self,
        path: &str,
        on_batch: BatchFn<'_>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.mkdir`: one level; fails when the path exists or its parent
    /// does not.
    fn mkdir(&self, path: &str) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.rmdir`: an empty directory only.
    fn rmdir(&self, path: &str) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.unlink`: a file (or a symlink itself), never a directory.
    fn unlink(&self, path: &str) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.rename`: never overwrites and never copies; fails across devices.
    fn rename(&self, from: &str, to: &str) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.readFile`: the whole file.
    fn read_file(&self, path: &str) -> impl Future<Output = Result<Vec<u8>, SessionError>> + Send;

    /// `sftp.writeFile`: creates or truncates `path`; fails when the parent is
    /// missing.
    fn write_file(&self, path: &str, data: &[u8]) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.setstat` with `atime` and `mtime` only, in whole seconds.
    fn set_times(
        &self,
        path: &str,
        atime_secs: u64,
        mtime_secs: u64,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;

    /// `sftp.fastGet`: copies `remote_path` to `local_path` (created or
    /// truncated; its parent must exist), calling `on_progress` with the bytes
    /// written so far after each chunk. A `Break` from the callback stops the
    /// transfer and fails it with [`SessionErrorKind::Canceled`]. A failed or
    /// canceled transfer may leave a partial `local_path` behind: removing it
    /// is the caller's job.
    fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        on_progress: ProgressFn<'_>,
    ) -> impl Future<Output = Result<(), SessionError>> + Send;
}
