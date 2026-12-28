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

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::task::JoinHandle;

use crate::desktop::logger::LogLevel;
use crate::remote::ssh::{ConnectFailure, SshConnection, SshTarget};

use super::backend::{Backend, ProgressFn, TransferOptions, TransferOutcome};
use super::duplicate_names::find_available_rel_path;
use super::errors::TransferError;
use super::pool::{connection_signature, ConnectionPool, Link, LinkOpener, LinkOptions, LostListener, SharedState};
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

    /// Uploads the local file to `remote` with several writes in flight at
    /// once, reporting `(bytes sent, total)` as it goes.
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
    pub fn from_connection(connection: &Value) -> Option<SftpTarget> {
        let login = SshTarget::from_connection(connection)?;
        let remote_path = connection.get("sftp")?.get("remotePath").and_then(Value::as_str).unwrap_or_default().to_string();
        Some(SftpTarget { login, remote_path })
    }
}

/// `posix.dirname`.
fn parent_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(index) => trimmed[..index].to_string(),
        None if path.starts_with('/') => "/".to_string(),
        None => ".".to_string(),
    }
}

/// `posix.normalize`: collapses repeated slashes, resolves `.` and `..`, and
/// drops a trailing slash.
fn normalize_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if kept.last().is_some_and(|last| *last != "..") {
                    kept.pop();
                } else if !absolute {
                    kept.push("..");
                }
            }
            other => kept.push(other),
        }
    }
    let joined = kept.join("/");
    match (absolute, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// `buildRemotePath`: `remote_base` and `rel_path` with backslashes turned
/// into slashes, joined as POSIX paths (repeated slashes collapse, `.` and
/// `..` resolve, no trailing slash).
pub fn build_remote_path(remote_base: &str, rel_path: &str) -> String {
    normalize_posix(&format!("{}/{}", remote_base.replace('\\', "/"), rel_path.replace('\\', "/")))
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
        job: &Job,
        on_progress: ProgressFn<'_>,
        options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        if options.signal.is_aborted() {
            return Err(TransferError::aborted());
        }
        let signature = connection_signature(&self.target.login);
        let lease = tokio::select! {
            biased;
            () = options.signal.aborted() => return Err(TransferError::aborted()),
            acquired = self.pool.acquire(&self.key, &signature, &self.target.login) => acquired?,
        };

        // Discarding the lease closes this job's SFTP channel, which is what
        // unblocks an upload stuck on it. An aborted SFTP write leaves its
        // channel in an unknown state, so it is never handed to another job;
        // the connection itself stays for the jobs running beside this one.
        // `lost`: the connection closed under the job; a pending SFTP request
        // is not always failed when that happens, so without this race the
        // job could wait for a reply forever.
        let shared = lease.shared();
        let outcome: Result<TransferOutcome, TransferError> = tokio::select! {
            biased;
            () = options.signal.aborted() => {
                lease.discard();
                return Err(TransferError::aborted());
            }
            lost = lease.lost() => Err(lost),
            result = upload_job(lease.channel().as_ref(), &shared, &self.target, job, on_progress, &options, &self.log) => result,
        };
        match &outcome {
            Ok(_) => lease.release(),
            Err(error) if leaves_connection_usable(error, job) => lease.release(),
            Err(_) => lease.retire(),
        }
        outcome
    }
}

/// A status reply from the SFTP server (a numeric status: no such file,
/// permission denied, failure) or an error reading the local source leaves
/// the link as it was. Anything else may mean the link itself broke, so no
/// new job gets it; the jobs already on it run until they end, and it closes
/// after the last.
fn leaves_connection_usable(error: &TransferError, job: &Job) -> bool {
    error.status.is_some() || error.path.as_deref().is_some_and(|path| path == job.src_path)
}

fn log_info(log: &LogFn, message: &str) {
    log(LogLevel::Info, message);
}

async fn upload_job<Channel: SftpChannel>(
    channel: &Channel,
    shared: &SharedState,
    target: &SftpTarget,
    job: &Job,
    on_progress: ProgressFn<'_>,
    options: &TransferOptions,
    log: &LogFn,
) -> Result<TransferOutcome, TransferError> {
    let remote_base = job.remote_dest.as_deref().unwrap_or(&target.remote_path);
    // A persisted target means this job already began an upload there:
    // whatever sits at that path is ours to resume, not a foreign duplicate.
    let attempted = job.target_rel_path.is_some();
    let mut target_rel = job.target_rel_path.clone().unwrap_or_else(|| job.rel_path.clone());
    let mut remote_path = build_remote_path(remote_base, &target_rel);

    log_info(log, &format!("SFTP checking remote: {remote_path}"));
    // An absent (or unreadable) remote proceeds with the upload.
    if let Ok(remote_stat) = channel.stat(&remote_path).await {
        if attempted || !options.protect_preexisting {
            // Skip only when the remote already holds a same-size copy.
            // Existence alone is not proof of a completed transfer: a
            // truncated leftover from an aborted run would otherwise count as
            // done. Size equality is the integrity rule (no checksum: we own
            // both ends and never partial-resume).
            let local_size = tokio::fs::metadata(&job.src_path).await.ok().map(|metadata| metadata.len());
            if local_size == Some(remote_stat.size) {
                log_info(log, &format!("SFTP skip (already transferred): {} \u{2192} {remote_path}", job.filename));
                return Ok(TransferOutcome { skipped: true, ..TransferOutcome::default() });
            }
            let local_text = local_size.map_or_else(|| "null".to_string(), |size| size.to_string());
            log_info(log, &format!("SFTP size mismatch, re-uploading: {} (local {local_text} vs remote {})", job.filename, remote_stat.size));
        } else if options.rename_duplicates {
            // Fresh job on a delete-local connection: the remote file is not
            // ours, regardless of size. Land next to it under a free
            // `name (n).ext`.
            target_rel = find_available_rel_path(&target_rel, |candidate| {
                let path = build_remote_path(remote_base, &candidate);
                async move { channel.stat(&path).await.is_ok() }
            })
            .await?;
            remote_path = build_remote_path(remote_base, &target_rel);
            log_info(log, &format!("SFTP duplicate name, uploading as: {target_rel}"));
        } else {
            log_info(log, &format!("SFTP duplicate name conflict (not uploading): {} \u{2192} {remote_path}", job.filename));
            return Ok(TransferOutcome { conflict: true, ..TransferOutcome::default() });
        }
    }

    (options.on_upload_start)(&target_rel);
    let remote_dir = parent_dir(&remote_path);
    let dir_was_known = locked_dirs(shared).contains(&remote_dir);
    make_remote_dirs(channel, &remote_dir, shared).await?;
    if let Err(error) = upload(channel, job, &remote_path, on_progress, log).await {
        // SFTP "no such file" on a folder taken from the cache: it was removed
        // on the NAS since this connection last saw it. Check the folders
        // again and try once more.
        if !dir_was_known || error.status != Some(2) {
            return Err(error);
        }
        log_info(log, &format!("SFTP folder gone since last seen, recreating: {remote_dir}"));
        locked_dirs(shared).clear();
        make_remote_dirs(channel, &remote_dir, shared).await?;
        upload(channel, job, &remote_path, on_progress, log).await?;
    }

    log_info(log, &format!("SFTP transfer complete: {} \u{2192} {remote_path}", job.filename));
    let renamed_to = (target_rel != job.rel_path).then_some(target_rel);
    Ok(TransferOutcome { renamed_to, ..TransferOutcome::default() })
}

fn locked_dirs(shared: &SharedState) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
    shared.known_dirs.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `mkdir -p`: creates `remote_dir` and the missing folders above it, parents
/// first. A folder that exists (or that another job created in between) is
/// fine; every folder seen or created is remembered on the connection.
async fn make_remote_dirs<Channel: SftpChannel>(channel: &Channel, remote_dir: &str, shared: &SharedState) -> Result<(), TransferError> {
    let mut missing: Vec<String> = Vec::new();
    let mut current = remote_dir.to_string();
    loop {
        if current.is_empty() || current == "/" || locked_dirs(shared).contains(&current) {
            break;
        }
        if channel.stat(&current).await.is_ok() {
            locked_dirs(shared).insert(current);
            break;
        }
        let parent = parent_dir(&current);
        missing.push(current);
        if parent == missing[missing.len() - 1] {
            break;
        }
        current = parent;
    }
    for directory in missing.into_iter().rev() {
        match channel.mkdir(&directory).await {
            Ok(()) => {}
            // Another job or process created it between the stat and the mkdir.
            Err(error) if matches!(error.status, Some(4 | 11)) => {}
            Err(error) => return Err(error),
        }
        locked_dirs(shared).insert(directory);
    }
    Ok(())
}

/// The upload itself, then the source's times copied onto the remote file.
async fn upload<Channel: SftpChannel>(
    channel: &Channel,
    job: &Job,
    remote_path: &str,
    on_progress: ProgressFn<'_>,
    log: &LogFn,
) -> Result<(), TransferError> {
    channel.upload(Path::new(&job.src_path), remote_path, on_progress).await?;

    // The remote file otherwise keeps the server's "now" as its times.
    let copied = async {
        let metadata = tokio::fs::metadata(&job.src_path).await.map_err(|error| error.to_string())?;
        let seconds = |time: std::io::Result<std::time::SystemTime>| {
            time.ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |elapsed| elapsed.as_secs())
        };
        let (accessed, modified) = (seconds(metadata.accessed()), seconds(metadata.modified()));
        channel.set_times(remote_path, accessed, modified).await.map_err(|error| error.message)
    }
    .await;
    if let Err(reason) = copied {
        log(LogLevel::Warn, &format!("SFTP setstat (timestamps) failed for {remote_path}: {reason}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The real link
// ---------------------------------------------------------------------------

/// Bytes sent by one SFTP write, and how many writes are kept in flight per
/// upload (about 2 MiB, the window an OpenSSH channel grants).
const WRITE_CHUNK: usize = 64 * 1024;
const WRITES_IN_FLIGHT: usize = 32;
/// How long the NAS may take to answer one SFTP request. Waking a spun-down
/// disk takes seconds, so this is generous; a dead link is noticed sooner by
/// the keepalives.
const REQUEST_TIMEOUT_SECS: u64 = 120;
/// How long closing an upload's handle may take after a failure.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

/// Dials real SSH connections with russh.
pub struct RusshLinkOpener {
    check: crate::remote::ssh::HostKeyCheck,
    log: LogFn,
}

impl RusshLinkOpener {
    /// `check` verifies a presented host key against the pins and never
    /// records one (see [`crate::config`]).
    pub fn new(check: crate::remote::ssh::HostKeyCheck) -> RusshLinkOpener {
        RusshLinkOpener { check, log: Arc::new(|_level, _message| {}) }
    }

    /// Logs one line per SSH connection opened, so a log shows how many a
    /// batch needed.
    pub fn with_log(mut self, log: LogFn) -> RusshLinkOpener {
        self.log = log;
        self
    }
}

/// A real SSH connection.
pub struct RusshLink {
    connection: Arc<SshConnection>,
    /// The tasks that report the connection closing; ended with it.
    watchers: Mutex<Vec<JoinHandle<()>>>,
    /// The runtime the connection was opened on.
    runtime: tokio::runtime::Handle,
}

/// A real SFTP channel on a [`RusshLink`].
pub struct RusshChannel {
    sftp: RawSftpSession,
}

/// The error kind of a failed TCP connect as the Node-style code the engine
/// reads.
fn connect_error_code(failure: &ConnectFailure) -> Option<&'static str> {
    use std::io::ErrorKind;
    let by_kind = match failure.io_kind? {
        ErrorKind::ConnectionRefused => "ECONNREFUSED",
        ErrorKind::ConnectionReset => "ECONNRESET",
        ErrorKind::ConnectionAborted => "ECONNABORTED",
        ErrorKind::TimedOut => "ETIMEDOUT",
        ErrorKind::BrokenPipe => "EPIPE",
        ErrorKind::HostUnreachable => "EHOSTUNREACH",
        ErrorKind::NetworkUnreachable => "ENETUNREACH",
        ErrorKind::NetworkDown => "ENETDOWN",
        _ => {
            // A name that does not resolve has no dedicated kind.
            let message = failure.message.to_lowercase();
            if message.contains("lookup address") || message.contains("no such host") || message.contains("os error 11001") {
                return Some("ENOTFOUND");
            }
            return None;
        }
    };
    Some(by_kind)
}

fn connect_error(failure: ConnectFailure) -> TransferError {
    match connect_error_code(&failure) {
        Some(code) => TransferError::os(code, failure.message),
        None => TransferError::message(failure.message),
    }
}

impl LinkOpener for RusshLinkOpener {
    type Link = RusshLink;

    async fn open(&self, target: &SshTarget, _options: &LinkOptions) -> Result<Arc<RusshLink>, TransferError> {
        // The ready timeout of [`LinkOptions::TRANSFERS`] is the login's own
        // 10 s limit; pinning is off because `check` never records a key.
        let connection = SshConnection::connect(target, self.check.clone()).await.map_err(connect_error)?;
        (self.log)(LogLevel::Info, &format!("SFTP connection opened for transfers: {}:{}", target.host, target.port));
        Ok(Arc::new(RusshLink {
            connection: Arc::new(connection),
            watchers: Mutex::new(Vec::new()),
            runtime: tokio::runtime::Handle::current(),
        }))
    }
}

impl Link for RusshLink {
    type Channel = RusshChannel;

    fn on_closed(&self, listener: LostListener) {
        let mut signal = self.connection.closed_signal();
        let watcher = tokio::spawn(async move {
            loop {
                let state = signal.borrow_and_update().clone();
                if let Some(cause) = state {
                    listener(cause);
                    return;
                }
                if signal.changed().await.is_err() {
                    // The connection was dropped without saying why.
                    listener(None);
                    return;
                }
            }
        });
        self.watchers.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(watcher);
    }

    /// `_on_lost` is not used: a channel the server ends fails the request in
    /// flight on it with a connection-lost error, which retires the lease.
    async fn open_channel(&self, _on_lost: LostListener) -> Result<Arc<RusshChannel>, TransferError> {
        let config = russh_sftp::client::Config { request_timeout_secs: REQUEST_TIMEOUT_SECS, ..russh_sftp::client::Config::default() };
        match self.connection.open_sftp(config).await {
            Ok(sftp) => Ok(Arc::new(RusshChannel { sftp })),
            Err(message) if self.connection.is_closed() => Err(TransferError::connection_lost(Some(&message))),
            Err(message) => Err(TransferError::message(message)),
        }
    }

    fn close_channel(&self, channel: &RusshChannel) {
        let _ = channel.sftp.close_session();
    }

    fn end(&self) {
        for watcher in self.watchers.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).drain(..) {
            watcher.abort();
        }
        let connection = self.connection.clone();
        // `end` may be called from a thread outside the runtime (the engine
        // stopping on quit), so the disconnect goes to the runtime the link
        // was opened on.
        self.runtime.spawn(async move { connection.disconnect().await });
    }
}

/// An SFTP failure as the engine reads it: a status reply keeps its numeric
/// status; anything that means the channel or connection is gone is a
/// connection-lost error.
fn sftp_error(error: SftpError) -> TransferError {
    match error {
        SftpError::Status(status) => {
            let code = status.status_code;
            let message = match code {
                StatusCode::NoSuchFile | StatusCode::PermissionDenied => code.to_string(),
                _ if status.error_message.is_empty() => code.to_string(),
                _ => status.error_message,
            };
            TransferError::sftp(code as u32, message)
        }
        SftpError::IO(message) | SftpError::UnexpectedBehavior(message) => TransferError::connection_lost(Some(&message)),
        SftpError::Timeout => TransferError::os("ETIMEDOUT", "Operation timed out"),
        SftpError::Limited(message) => TransferError::message(message),
        SftpError::UnexpectedPacket => TransferError::message("Unexpected SFTP reply"),
    }
}

/// Fills `buffer` from `file`; fewer bytes than the buffer holds mean the end
/// of the file.
async fn read_chunk(file: &mut tokio::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = file.read(&mut buffer[filled..]).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

impl RusshChannel {
    /// Sends the file with up to [`WRITES_IN_FLIGHT`] writes unanswered, so
    /// the link stays full while the NAS acknowledges; progress is what the
    /// server has acknowledged.
    async fn send_file(
        &self,
        file: &mut tokio::fs::File,
        local_text: &str,
        handle: &russh_sftp::protocol::SftpHandle,
        total: u64,
        on_progress: ProgressFn<'_>,
    ) -> Result<(), TransferError> {
        let mut in_flight = VecDeque::new();
        let mut buffer = vec![0u8; WRITE_CHUNK];
        let (mut offset, mut acknowledged) = (0u64, 0u64);
        loop {
            while in_flight.len() < WRITES_IN_FLIGHT && offset < total {
                let read = read_chunk(file, &mut buffer).await.map_err(|error| TransferError::local_io(local_text, &error))?;
                if read == 0 {
                    break;
                }
                let pending = self.sftp.write_nowait(handle, offset, &buffer[..read]).map_err(sftp_error)?;
                in_flight.push_back((pending, read as u64));
                offset += read as u64;
            }
            let Some((pending, length)) = in_flight.pop_front() else { return Ok(()) };
            pending.await.map_err(sftp_error)?;
            acknowledged += length;
            on_progress(acknowledged, total);
        }
    }
}

impl SftpChannel for RusshChannel {
    async fn stat(&self, path: &str) -> Result<RemoteStat, TransferError> {
        let reply = self.sftp.stat(path.to_string()).await.map_err(sftp_error)?;
        Ok(RemoteStat { size: reply.attrs.size.unwrap_or(0), is_dir: reply.attrs.is_dir() })
    }

    async fn mkdir(&self, path: &str) -> Result<(), TransferError> {
        self.sftp.mkdir(path.to_string(), FileAttributes::empty()).await.map(|_| ()).map_err(sftp_error)
    }

    async fn upload(&self, local: &Path, remote: &str, on_progress: ProgressFn<'_>) -> Result<(), TransferError> {
        let local_text = local.to_string_lossy().into_owned();
        // The source opens first, so a missing file never leaves an empty
        // one on the remote.
        let mut file = tokio::fs::File::open(local).await.map_err(|error| TransferError::local_io(&local_text, &error))?;
        let total = file.metadata().await.map_err(|error| TransferError::local_io(&local_text, &error))?.len();
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
        let handle = self.sftp.open(remote.to_string(), flags, FileAttributes::empty()).await.map_err(sftp_error)?.handle;
        match self.send_file(&mut file, &local_text, &handle, total, on_progress).await {
            Ok(()) => {
                self.sftp.close(handle).await.map_err(sftp_error)?;
                on_progress(total, total);
                Ok(())
            }
            Err(error) => {
                // Best effort: a failed upload must not leave its handle open
                // on a channel that may be reused.
                let _ = tokio::time::timeout(CLEANUP_TIMEOUT, self.sftp.close(handle)).await;
                Err(error)
            }
        }
    }

    async fn set_times(&self, path: &str, atime_seconds: u64, mtime_seconds: u64) -> Result<(), TransferError> {
        let attributes = FileAttributes {
            atime: Some(u32::try_from(atime_seconds).unwrap_or(u32::MAX)),
            mtime: Some(u32::try_from(mtime_seconds).unwrap_or(u32::MAX)),
            ..FileAttributes::empty()
        };
        self.sftp.setstat(path.to_string(), attributes).await.map(|_| ()).map_err(sftp_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parent_of_a_path_follows_posix_dirname() {
        assert_eq!(parent_dir("/a/b/c"), "/a/b");
        assert_eq!(parent_dir("/a"), "/");
        assert_eq!(parent_dir("/"), "/");
        assert_eq!(parent_dir("a"), ".");
        assert_eq!(parent_dir("/a/b/"), "/a");
    }

    #[test]
    fn normalizing_resolves_dots_and_repeated_slashes() {
        assert_eq!(normalize_posix("/a/./b//c/../d/"), "/a/b/d");
        assert_eq!(normalize_posix("/.."), "/");
        assert_eq!(normalize_posix("a/../.."), "..");
        assert_eq!(normalize_posix(""), ".");
    }

    #[test]
    fn a_connect_failure_gets_the_code_its_os_error_kind_names() {
        let failure = |kind, message: &str| ConnectFailure { message: message.to_string(), io_kind: Some(kind) };
        let refused = failure(std::io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(connect_error_code(&refused), Some("ECONNREFUSED"));
        let unresolved = failure(std::io::ErrorKind::Other, "failed to lookup address information");
        assert_eq!(connect_error_code(&unresolved), Some("ENOTFOUND"));
        let login = ConnectFailure { message: "All configured authentication methods failed".into(), io_kind: None };
        assert_eq!(connect_error_code(&login), None);
    }

    #[test]
    fn a_status_reply_keeps_its_numeric_status_and_the_canonical_text_of_codes_2_and_3() {
        let status = |code: StatusCode, message: &str| {
            sftp_error(SftpError::Status(russh_sftp::protocol::Status {
                id: 1,
                status_code: code,
                error_message: message.to_string(),
                language_tag: String::new(),
            }))
        };
        let missing = status(StatusCode::NoSuchFile, "no such file or directory");
        assert_eq!((missing.status, missing.message.as_str()), (Some(2), "No such file"));
        let failure = status(StatusCode::Failure, "disk full");
        assert_eq!((failure.status, failure.message.as_str()), (Some(4), "disk full"));
        let lost = sftp_error(SftpError::IO("broken pipe".into()));
        assert_eq!(lost.message, "Connection lost: broken pipe");
        assert!(lost.status.is_none());
    }

}
