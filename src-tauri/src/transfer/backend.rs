//! The seam between the engine and the protocols: a [`Backend`] moves one job
//! to one remote, a [`BackendFactory`] picks and builds the backend for a
//! connection record (`electron/transfer/create-backend.js`).

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::Notify;

use super::errors::TransferError;
use super::pool::{ConnectionPool, LinkOpener};
use super::queue_data::Job;
use super::sftp::{SftpBackend, SftpTarget};
use super::smb::{ShareAuth, ShareRoot, SmbBackend, SmbTarget};
use super::LogFn;

/// Cancels a running transfer: the engine hands one signal to each job and
/// aborts it on cancel and interrupt. Cloning shares the signal.
#[derive(Clone, Default)]
pub struct AbortSignal {
    inner: Arc<AbortState>,
}

#[derive(Default)]
struct AbortState {
    aborted: AtomicBool,
    notify: Notify,
}

impl AbortSignal {
    pub fn new() -> AbortSignal {
        AbortSignal::default()
    }

    /// Aborts; idempotent.
    pub fn abort(&self) {
        self.inner.aborted.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_aborted(&self) -> bool {
        self.inner.aborted.load(Ordering::SeqCst)
    }

    /// Resolves once the signal is aborted (at once if it already is).
    pub async fn aborted(&self) {
        loop {
            let waiting = self.inner.notify.notified();
            if self.is_aborted() {
                return;
            }
            waiting.await;
        }
    }
}

/// Progress of one transfer: bytes sent so far and the file's total size.
pub type ProgressFn<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

/// Called with the remote rel path a job resolved to, before its first byte
/// is written.
pub type UploadStartFn = Arc<dyn Fn(&str) + Send + Sync>;

/// What the engine asks of a backend for one job.
#[derive(Clone)]
pub struct TransferOptions {
    pub signal: AbortSignal,
    /// A delete-local connection: never skip past or overwrite a remote file
    /// this job did not write.
    pub protect_preexisting: bool,
    /// Resolve a name clash as `name (n).ext` instead of reporting a conflict.
    pub rename_duplicates: bool,
    /// The backend commits its resolved target (possibly a `name (n)`
    /// duplicate) here before the first byte, so a retry resumes the same
    /// path instead of treating its own partial upload as a foreign file.
    pub on_upload_start: UploadStartFn,
}

/// How a transfer ended when it did not fail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferOutcome {
    /// The remote already held a same-size copy; nothing was sent.
    pub skipped: bool,
    /// A fresh job on a delete-local connection met a remote file it did not
    /// write and the connection does not rename duplicates; nothing was sent.
    pub conflict: bool,
    /// The rel path the file landed under when it is not the job's own
    /// (`show/a (2).mkv`).
    pub renamed_to: Option<String>,
}

/// Moves one job to one remote.
///
/// Contract every backend keeps (the engine and its suite rely on it):
///
/// - The remote path is `job.remote_dest` (else the connection's remote path)
///   joined with `job.target_rel_path` (else `job.rel_path`); backslashes are
///   slashes and repeated slashes collapse.
/// - A job with a `target_rel_path` has already begun there: whatever sits at
///   that path is its own, never a conflict and never renamed again.
/// - A remote file at the path counts as already transferred only when its
///   size equals the local size (`skipped`); a different size is overwritten.
///   On a `protect_preexisting` fresh job any existing file is not the job's:
///   it is renamed past (`rename_duplicates`) or reported as `conflict`.
/// - `on_upload_start` is called with the final rel path before any byte is
///   written, and not at all on a skip or conflict.
/// - Missing remote folders are created parents first.
/// - The source's access and modification times, in whole seconds, are copied
///   to the remote file; failing to do so is logged and not an error.
/// - Aborting the signal ends the transfer within a moment with
///   [`TransferError::aborted`].
pub trait Backend: Send + Sync {
    fn transfer(
        &self,
        job: &Job,
        on_progress: ProgressFn<'_>,
        options: TransferOptions,
    ) -> impl Future<Output = Result<TransferOutcome, TransferError>> + Send;
}

/// Builds the backend for a connection and owns whatever the backends of one
/// engine share (the SSH connection pool).
pub trait BackendFactory: Send + Sync + 'static {
    type Backend: Backend + 'static;

    /// The backend for `connection` (a record from the config). An unknown
    /// `type` fails with the message `Unknown connection type: "<type>"`.
    fn create(&self, connection: &Value) -> impl Future<Output = Result<Self::Backend, TransferError>> + Send;

    /// Closes the connections idle for the idle period; how many it closed.
    fn close_idle(&self) -> usize;

    /// Closes idle connections now and busy ones when their last job ends.
    fn close_all(&self);
}

/// The backend of a `sftp` or `smb` connection.
pub enum ProtocolBackend<Opener: LinkOpener>
{
    Sftp(SftpBackend<Opener>),
    Smb(SmbBackend),
}

/// `createBackend`: `sftp` connections run over the shared pool, `smb` ones
/// over UNC paths, anything else is an error.
pub struct ProtocolFactory<Opener: LinkOpener>
{
    pub pool: Arc<ConnectionPool<Opener>>,
    pub share_auth: Arc<dyn ShareAuth>,
    pub log: LogFn,
}

impl<Opener: LinkOpener> Backend for ProtocolBackend<Opener>
{
    async fn transfer(
        &self,
        job: &Job,
        on_progress: ProgressFn<'_>,
        options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        match self {
            ProtocolBackend::Sftp(backend) => backend.transfer(job, on_progress, options).await,
            ProtocolBackend::Smb(backend) => backend.transfer(job, on_progress, options).await,
        }
    }
}

impl<Opener: LinkOpener> BackendFactory for ProtocolFactory<Opener>
{
    type Backend = ProtocolBackend<Opener>;

    async fn create(&self, connection: &Value) -> Result<ProtocolBackend<Opener>, TransferError> {
        let kind = connection.get("type").and_then(Value::as_str);
        match kind {
            Some("sftp") => {
                let target = SftpTarget::from_connection(connection)
                    .ok_or_else(|| TransferError::message("The SFTP connection has no host."))?;
                let key = connection.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                Ok(ProtocolBackend::Sftp(SftpBackend::new(self.pool.clone(), key, target, self.log.clone())))
            }
            Some("smb") => {
                let target = SmbTarget::from_connection(connection)
                    .ok_or_else(|| TransferError::message("The SMB connection has no host or share."))?;
                Ok(ProtocolBackend::Smb(SmbBackend::new(target, self.share_auth.clone(), ShareRoot::Unc, self.log.clone())))
            }
            other => Err(TransferError::message(format!("Unknown connection type: \"{}\"", other.unwrap_or("undefined")))),
        }
    }

    fn close_idle(&self) -> usize {
        self.pool.close_idle()
    }

    fn close_all(&self) {
        self.pool.close_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::pool::{Link, LinkOptions, LostListener};
    use crate::transfer::sftp::{RemoteStat, SftpChannel};
    use crate::transfer::SystemClock;
    use serde_json::json;

    struct NoChannel;

    impl SftpChannel for NoChannel {
        async fn stat(&self, _path: &str) -> Result<RemoteStat, TransferError> {
            unreachable!()
        }
        async fn mkdir(&self, _path: &str) -> Result<(), TransferError> {
            unreachable!()
        }
        async fn upload(&self, _local: &std::path::Path, _remote: &str, _on_progress: ProgressFn<'_>) -> Result<(), TransferError> {
            unreachable!()
        }
        async fn set_times(&self, _path: &str, _atime_seconds: u64, _mtime_seconds: u64) -> Result<(), TransferError> {
            unreachable!()
        }
    }

    struct NoLink;

    impl Link for NoLink {
        type Channel = NoChannel;
        fn on_closed(&self, _listener: LostListener) {}
        async fn open_channel(&self, _on_lost: LostListener) -> Result<Arc<NoChannel>, TransferError> {
            unreachable!()
        }
        fn close_channel(&self, _channel: &NoChannel) {}
        fn end(&self) {}
    }

    struct NoOpener;

    impl LinkOpener for NoOpener {
        type Link = NoLink;
        async fn open(&self, _target: &crate::remote::ssh::SshTarget, _options: &LinkOptions) -> Result<Arc<NoLink>, TransferError> {
            unreachable!()
        }
    }

    struct NoAuth;

    impl ShareAuth for NoAuth {
        fn net_use(&self, _unc_share: &str, _username: &str, _password: &str) -> Result<(), TransferError> {
            Ok(())
        }
    }

    fn factory() -> ProtocolFactory<NoOpener> {
        ProtocolFactory {
            pool: ConnectionPool::new(NoOpener, Arc::new(SystemClock), 1000),
            share_auth: Arc::new(NoAuth),
            log: Arc::new(|_level, _message| {}),
        }
    }

    #[tokio::test]
    async fn builds_the_backend_of_each_connection_type() {
        let factory = factory();
        let sftp = json!({ "id": "c1", "type": "sftp", "sftp": { "host": "nas.local", "remotePath": "/m" } });
        let smb = json!({ "id": "c2", "type": "smb", "smb": { "host": "nas.local", "share": "media", "remotePath": "/m" } });
        assert!(matches!(factory.create(&sftp).await, Ok(ProtocolBackend::Sftp(_))));
        assert!(matches!(factory.create(&smb).await, Ok(ProtocolBackend::Smb(_))));
    }

    #[tokio::test]
    async fn rejects_an_unknown_type_and_a_record_without_a_host() {
        let factory = factory();
        let unknown = factory.create(&json!({ "type": "ftp" })).await.err().unwrap();
        assert_eq!(unknown.message, "Unknown connection type: \"ftp\"");
        assert!(factory.create(&json!({ "type": "sftp", "sftp": { "host": "" } })).await.is_err());
        assert!(factory.create(&json!({ "type": "smb", "smb": { "host": "nas.local" } })).await.is_err());
    }
}
