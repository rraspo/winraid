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
use super::sftp::SftpBackend;
use super::smb::{ShareAuth, SmbBackend};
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
        _job: &Job,
        _on_progress: ProgressFn<'_>,
        _options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        todo!("ProtocolBackend::transfer")
    }
}

impl<Opener: LinkOpener> BackendFactory for ProtocolFactory<Opener>
{
    type Backend = ProtocolBackend<Opener>;

    async fn create(&self, _connection: &Value) -> Result<ProtocolBackend<Opener>, TransferError> {
        todo!("ProtocolFactory::create")
    }

    fn close_idle(&self) -> usize {
        todo!("ProtocolFactory::close_idle")
    }

    fn close_all(&self) {
        todo!("ProtocolFactory::close_all")
    }
}
