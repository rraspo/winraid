//! The SFTP backend (`electron/backends/sftp.js`): one job over one channel
//! leased from the engine's [`ConnectionPool`], plus the russh link the
//! pool dials in the app.
//!
//! The backend is written against [`SftpChannel`], so the contract suite runs
//! it over an in-memory NAS. The real channel and link are
//! [`RusshLinkOpener`] / [`RusshLink`] / [`RusshChannel`]: they reuse the
//! login code of [`crate::remote::ssh`] (key or password, the 10 s handshake
//! timeout, keepalives every 10 s with 3 missed ending the link) and verify
//! host keys against the pins in [`crate::config`] without ever writing them.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use crate::remote::ssh::SshTarget;

use super::backend::{Backend, ProgressFn, TransferOptions, TransferOutcome};
use super::errors::TransferError;
use super::pool::{ConnectionPool, Link, LinkOpener, LinkOptions, LostListener};
use super::queue_data::Job;
use super::LogFn;

/// What the backend needs to know about a remote path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteStat {
    pub size: u64,
    pub is_dir: bool,
}

/// The SFTP calls a job makes. Paths are passed to the server untouched.
pub trait SftpChannel: Send + Sync {
    /// `stat`; a missing path fails with SFTP status 2 and the message
    /// `No such file`.
    fn stat(&self, path: &str) -> impl Future<Output = Result<RemoteStat, TransferError>> + Send;

    /// `mkdir`; an existing path fails with status 4 (or 11).
    fn mkdir(&self, path: &str) -> impl Future<Output = Result<(), TransferError>> + Send;

    /// Uploads the local file to `remote` with several 256 KiB writes in
    /// flight (8 at a time), reporting `(bytes sent, total)` as it goes.
    /// An unreadable source fails with a local error (code `ENOENT`, `path`
    /// set to the source).
    fn upload(
        &self,
        local: &Path,
        remote: &str,
        on_progress: ProgressFn<'_>,
    ) -> impl Future<Output = Result<(), TransferError>> + Send;

    /// `setstat` of the access and modification times, in whole seconds.
    fn set_times(
        &self,
        path: &str,
        atime_seconds: u64,
        mtime_seconds: u64,
    ) -> impl Future<Output = Result<(), TransferError>> + Send;
}

/// The settings of an `sftp` connection record, as the backend uses them.
#[derive(Debug, Clone)]
pub struct SftpTarget {
    pub login: SshTarget,
    /// The connection's remote root (`remotePath`).
    pub remote_path: String,
}

impl SftpTarget {
    /// Reads the `sftp` block of a connection record; `None` unless it is an
    /// SFTP record with a host.
    pub fn from_connection(_connection: &serde_json::Value) -> Option<SftpTarget> {
        todo!("SftpTarget::from_connection")
    }
}

/// `buildRemotePath`: `remote_base` and `rel_path` with backslashes turned
/// into slashes, joined as POSIX paths (repeated slashes collapse, `.` and
/// `..` resolve, no trailing slash).
pub fn build_remote_path(_remote_base: &str, _rel_path: &str) -> String {
    todo!("build_remote_path")
}

/// One job's upload over a leased channel.
///
/// Behaviour, in order (all of [`Backend`]'s contract plus):
///
/// 1. Acquire a lease on `key` with the connection's signature; the
///    connection is dialled on the first job and reused by every job after.
/// 2. Race the whole upload against the abort signal and the lease's `lost`
///    future. Abort: discard the lease (closing this channel unblocks an
///    upload stuck on it) and fail with [`TransferError::aborted`]. Lost:
///    fail with the `Connection lost` error even though no reply came.
/// 3. `stat` the target. An existing file follows [`Backend`]'s skip,
///    overwrite, rename or conflict rules; the rename probes `name (1)`,
///    `name (2)`, ... for the first free one.
/// 4. Call `on_upload_start`, create the folder chain (a folder is stat'ed
///    once per connection: known folders are remembered in
///    [`super::pool::SharedState`]), upload, copy the times.
/// 5. An upload that fails with `No such file` (status 2) right after the
///    folder was taken from that memory means it was removed since: forget
///    the memory, recreate the chain and upload once more. Any other failure
///    (or status 2 on a folder checked just now) is reported as it came.
/// 6. After success, or an error that proves the link is fine (an SFTP status
///    reply, or a failure reading the local source), release the lease; after
///    any other error retire it, so no new job gets that connection and it
///    closes after the last job on it ends.
pub struct SftpBackend<Opener: LinkOpener> {
    pool: Arc<ConnectionPool<Opener>>,
    key: String,
    target: SftpTarget,
    log: LogFn,
}

impl<Opener: LinkOpener> SftpBackend<Opener> {
    pub fn new(pool: Arc<ConnectionPool<Opener>>, key: String, target: SftpTarget, log: LogFn) -> SftpBackend<Opener> {
        SftpBackend { pool, key, target, log }
    }
}

impl<Opener: LinkOpener> Backend for SftpBackend<Opener> {
    async fn transfer(
        &self,
        _job: &Job,
        _on_progress: ProgressFn<'_>,
        _options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        let _ = (&self.pool, &self.key, &self.target, &self.log);
        todo!("SftpBackend::transfer")
    }
}

/// Dials real SSH connections with russh.
pub struct RusshLinkOpener {
    _private: (),
}

impl RusshLinkOpener {
    /// `check` verifies a presented host key against the pins and never
    /// records one (see [`crate::config`]).
    pub fn new(_check: crate::remote::ssh::HostKeyCheck) -> RusshLinkOpener {
        todo!("RusshLinkOpener::new")
    }
}

/// A real SSH connection.
pub struct RusshLink {
    _private: (),
}

/// A real SFTP channel on a [`RusshLink`].
pub struct RusshChannel {
    _private: (),
}

impl LinkOpener for RusshLinkOpener {
    type Link = RusshLink;

    async fn open(&self, _target: &SshTarget, _options: &LinkOptions) -> Result<Arc<RusshLink>, TransferError> {
        todo!("RusshLinkOpener::open")
    }
}

impl Link for RusshLink {
    type Channel = RusshChannel;

    fn on_closed(&self, _listener: LostListener) {
        todo!("RusshLink::on_closed")
    }

    async fn open_channel(&self, _on_lost: LostListener) -> Result<Arc<RusshChannel>, TransferError> {
        todo!("RusshLink::open_channel")
    }

    fn close_channel(&self, _channel: &RusshChannel) {
        todo!("RusshLink::close_channel")
    }

    fn end(&self) {
        todo!("RusshLink::end")
    }
}

impl SftpChannel for RusshChannel {
    async fn stat(&self, _path: &str) -> Result<RemoteStat, TransferError> {
        todo!("RusshChannel::stat")
    }

    async fn mkdir(&self, _path: &str) -> Result<(), TransferError> {
        todo!("RusshChannel::mkdir")
    }

    async fn upload(&self, _local: &Path, _remote: &str, _on_progress: ProgressFn<'_>) -> Result<(), TransferError> {
        todo!("RusshChannel::upload")
    }

    async fn set_times(&self, _path: &str, _atime_seconds: u64, _mtime_seconds: u64) -> Result<(), TransferError> {
        todo!("RusshChannel::set_times")
    }
}
