//! The real [`RemoteSession`]: one russh connection carrying an SFTP
//! subsystem channel plus an exec channel per command, set up the way
//! `createSshConnection` in `electron/ssh-connection.js` sets up an ssh2
//! client (password or private key, keepalive every 10 s with 3 missed
//! allowed, trust-on-first-use host keys).

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::stream::{FuturesOrdered, StreamExt};
use russh::client::{self, Handle};
use russh::keys::{load_secret_key, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::RawSftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode};
use serde_json::Value;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

use super::session::{BatchFn, ChunkFn, DirItem, ExecOutput, FileAttrs, ProgressFn, RemoteSession};
use super::{SessionError, SessionErrorKind};

/// Time allowed for the TCP connect, the handshake and authentication.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const KEEPALIVE_MAX: usize = 3;
/// Bytes asked for by one SFTP read, and how many reads are kept in flight
/// during a download.
const READ_CHUNK: u32 = 64 * 1024;
const READS_IN_FLIGHT: usize = 16;
/// Bytes sent by one SFTP write.
const WRITE_CHUNK: usize = 32 * 1024;

/// Where and how to log in: the `sftp` block of a connection record.
#[derive(Clone)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Already decrypted and trimmed; `None` when empty.
    pub password: Option<String>,
    pub key_path: Option<String>,
}

impl std::fmt::Debug for SshTarget {
    // Never prints the password.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SshTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("key_path", &self.key_path)
            .finish_non_exhaustive()
    }
}

impl SshTarget {
    /// Reads a connection record as the config view holds it (passwords in
    /// plaintext). `None` unless it is an SFTP connection with a host.
    pub fn from_connection(connection: &Value) -> Option<SshTarget> {
        if connection.get("type").and_then(Value::as_str) != Some("sftp") {
            return None;
        }
        let sftp = connection.get("sftp")?;
        let text = |field: &str| sftp.get(field).and_then(Value::as_str).unwrap_or_default().to_string();
        let host = text("host");
        if host.is_empty() {
            return None;
        }
        // `cfg.port || 22`: a missing, zero or non-numeric port means 22.
        let port = match sftp.get("port") {
            Some(Value::Number(number)) => number.as_u64().and_then(|port| u16::try_from(port).ok()).unwrap_or(0),
            Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
            _ => 0,
        };
        let password = Some(text("password").trim().to_string()).filter(|password| !password.is_empty());
        let key_path = Some(text("keyPath")).filter(|path| !path.is_empty());
        Some(SshTarget { host, port: if port == 0 { 22 } else { port }, username: text("username"), password, key_path })
    }
}

/// `expandKeyPath`: a leading `~` (and one separator after it) becomes the
/// user's home folder.
pub fn expand_key_path(key_path: &str) -> PathBuf {
    let Some(rest) = key_path.strip_prefix('~') else {
        return PathBuf::from(key_path);
    };
    let rest = rest.strip_prefix(['/', '\\']).unwrap_or(rest);
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
    PathBuf::from(home).join(rest)
}

/// The message `createSshConnection` rejects with when the presented host key
/// differs from the pinned one.
pub fn host_key_changed_message(host: &str, pinned: &str, presented: &str) -> String {
    format!(
        "The host key for {host} changed. It may be a different machine. Expected {pinned}, got {presented}. \
         If you re-installed or replaced the NAS, forget the saved key for this host and reconnect."
    )
}

/// Checks a presented raw host key for `host:port`: `Ok(())` to trust it,
/// `Err(message)` to refuse the connection with that message.
pub type HostKeyCheck = Arc<dyn Fn(&str, u16, &[u8]) -> Result<(), String> + Send + Sync>;

/// What a connection reports once it is over: `None` while it lives, then
/// `Some(None)` for a hang-up by the server and `Some(Some(reason))` for a
/// failure (a reset, unanswered keepalives).
pub type ClosedSignal = tokio::sync::watch::Receiver<Option<Option<String>>>;

struct ClientHandler {
    host: String,
    port: u16,
    check: HostKeyCheck,
    refusal: Arc<Mutex<Option<String>>>,
    closed: tokio::sync::watch::Sender<Option<Option<String>>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn disconnected(&mut self, reason: client::DisconnectReason<Self::Error>) -> Result<(), Self::Error> {
        match reason {
            client::DisconnectReason::ReceivedDisconnect(_) => {
                self.closed.send_replace(Some(None));
                Ok(())
            }
            client::DisconnectReason::Error(error) => {
                self.closed.send_replace(Some(Some(error.to_string())));
                Err(error)
            }
        }
    }

    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let raw = match server_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.to_bytes(),
            PublicKeyOrCertificate::Certificate(certificate) => certificate.to_bytes(),
        };
        let Ok(raw) = raw else {
            return Ok(false);
        };
        match (self.check)(&self.host, self.port, &raw) {
            Ok(()) => Ok(true),
            Err(message) => {
                if let Ok(mut refusal) = self.refusal.lock() {
                    *refusal = Some(message);
                }
                Ok(false)
            }
        }
    }
}

/// Why a connection could not be made: the message the Electron build
/// reports, and the OS error kind when the TCP connect itself failed (so a
/// caller can tell "the NAS is unreachable" from "the login was refused").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectFailure {
    pub message: String,
    pub io_kind: Option<std::io::ErrorKind>,
}

impl From<String> for ConnectFailure {
    fn from(message: String) -> ConnectFailure {
        ConnectFailure { message, io_kind: None }
    }
}

/// A connected, authenticated SSH connection that carries no channel yet.
pub struct SshConnection {
    handle: Handle<ClientHandler>,
    closed: ClosedSignal,
}

impl SshConnection {
    /// Connects, verifies the host key through `check`, and logs in (a key
    /// file first when the target has one, then the password). Errors are
    /// the messages the Electron build reports (`Cannot read key file: ...`,
    /// the host-key-changed text, the transport's own message).
    pub async fn connect(target: &SshTarget, check: HostKeyCheck) -> Result<SshConnection, ConnectFailure> {
        let key = match &target.key_path {
            Some(key_path) => Some(
                load_secret_key(expand_key_path(key_path), None)
                    .map_err(|error| format!("Cannot read key file: {error}"))?,
            ),
            None => None,
        };
        let refusal = Arc::new(Mutex::new(None));
        let (closed_sender, closed) = tokio::sync::watch::channel(None);
        let handler = ClientHandler {
            host: target.host.clone(),
            port: target.port,
            check,
            refusal: refusal.clone(),
            closed: closed_sender,
        };
        let mut config = client::Config::default();
        config.keepalive_interval = Some(KEEPALIVE_INTERVAL);
        config.keepalive_max = KEEPALIVE_MAX;
        config.nodelay = true;
        let config = Arc::new(config);
        let login = async {
            let connected = client::connect(config, (target.host.as_str(), target.port), handler).await;
            let mut handle = match connected {
                Ok(handle) => handle,
                Err(error) => {
                    let refused = refusal.lock().ok().and_then(|mut refusal| refusal.take());
                    let io_kind = match (&refused, &error) {
                        (None, russh::Error::IO(io_error)) => Some(io_error.kind()),
                        _ => None,
                    };
                    return Err(ConnectFailure { message: refused.unwrap_or_else(|| error.to_string()), io_kind });
                }
            };
            let mut authenticated = false;
            if let Some(key) = key {
                let hash = handle.best_supported_rsa_hash().await.map_err(|error| error.to_string())?.flatten();
                authenticated = handle
                    .authenticate_publickey(target.username.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
                    .map_err(|error| error.to_string())?
                    .success();
            }
            if !authenticated {
                if let Some(password) = &target.password {
                    authenticated = handle
                        .authenticate_password(target.username.clone(), password.clone())
                        .await
                        .map_err(|error| error.to_string())?
                        .success();
                }
            }
            if !authenticated {
                return Err(ConnectFailure::from("All configured authentication methods failed".to_string()));
            }
            Ok(handle)
        };
        let handle = tokio::time::timeout(CONNECT_TIMEOUT, login)
            .await
            .map_err(|_| ConnectFailure::from("Timed out while waiting for handshake".to_string()))??;
        Ok(SshConnection { handle, closed })
    }

    /// Opens an SFTP subsystem channel on the connection.
    pub async fn open_sftp(&self, config: russh_sftp::client::Config) -> Result<RawSftpSession, String> {
        let channel = self.handle.channel_open_session().await.map_err(|error| error.to_string())?;
        channel.request_subsystem(true, "sftp").await.map_err(|error| error.to_string())?;
        let sftp = RawSftpSession::new_with_config(channel.into_stream(), config);
        tokio::time::timeout(CONNECT_TIMEOUT, sftp.init())
            .await
            .map_err(|_| "Timed out while opening the SFTP channel".to_string())?
            .map_err(|error| error.to_string())?;
        Ok(sftp)
    }

    /// Tells when the connection is over, and why.
    pub fn closed_signal(&self) -> ClosedSignal {
        self.closed.clone()
    }

    /// True once the connection has dropped.
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// Hangs up. Best effort.
    pub async fn disconnect(&self) {
        let _ = self.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }
}

/// A connected, authenticated session with its SFTP channel open.
pub struct SshSession {
    handle: Handle<ClientHandler>,
    sftp: RawSftpSession,
}

impl SshSession {
    /// Connects, verifies the host key through `check`, logs in and opens the
    /// SFTP subsystem (see [`SshConnection::connect`] for the errors).
    pub async fn connect(target: &SshTarget, check: HostKeyCheck) -> Result<SshSession, String> {
        let connection = SshConnection::connect(target, check).await.map_err(|failure| failure.message)?;
        let sftp = connection.open_sftp(russh_sftp::client::Config::default()).await?;
        Ok(SshSession { handle: connection.handle, sftp })
    }

    /// True once the connection has dropped (keepalives unanswered, the server
    /// hung up); a pool must not hand the session out again.
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    /// Hangs up. Best effort.
    pub async fn close(&self) {
        let _ = self.sftp.close_session();
        let _ = self.handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    async fn open_exec(&self, command: &str) -> Result<russh::Channel<client::Msg>, SessionError> {
        let channel = self.handle.channel_open_session().await.map_err(|error| self.transport_error(error))?;
        channel.exec(true, command).await.map_err(|error| self.transport_error(error))?;
        Ok(channel)
    }

    /// A refused channel on a live connection is a refused exec; on a dropped
    /// connection it is a lost channel.
    fn transport_error(&self, error: russh::Error) -> SessionError {
        if self.handle.is_closed() {
            SessionError::new(SessionErrorKind::ChannelLost, error.to_string())
        } else {
            SessionError::new(SessionErrorKind::ExecRefused, error.to_string())
        }
    }

    fn lost(&self) -> SessionError {
        SessionError::new(SessionErrorKind::ChannelLost, "The connection to the NAS was lost")
    }

    async fn close_handle(&self, handle: SftpHandle) {
        let _ = self.sftp.close(handle).await;
    }
}

fn sftp_error(error: SftpError) -> SessionError {
    match error {
        SftpError::Status(status) => {
            let kind = match status.status_code {
                StatusCode::NoSuchFile => SessionErrorKind::NoSuchFile,
                StatusCode::PermissionDenied => SessionErrorKind::PermissionDenied,
                StatusCode::Failure => SessionErrorKind::Failure,
                StatusCode::ConnectionLost | StatusCode::NoConnection => SessionErrorKind::ChannelLost,
                _ => SessionErrorKind::Other,
            };
            let message = if status.error_message.is_empty() {
                status.status_code.to_string()
            } else {
                status.error_message
            };
            SessionError::new(kind, message)
        }
        SftpError::IO(message) => SessionError::new(SessionErrorKind::ChannelLost, message),
        other => SessionError::new(SessionErrorKind::Other, other.to_string()),
    }
}

fn is_eof(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::Eof)
}

fn file_attrs(attrs: &FileAttributes) -> FileAttrs {
    FileAttrs {
        mode: attrs.permissions,
        size: attrs.size,
        uid: attrs.uid,
        gid: attrs.gid,
        atime: attrs.atime.map(u64::from),
        mtime: attrs.mtime.map(u64::from),
    }
}

fn local_error(error: std::io::Error) -> SessionError {
    SessionError::new(SessionErrorKind::Other, error.to_string())
}

impl RemoteSession for SshSession {
    async fn exec(&self, command: &str) -> Result<ExecOutput, SessionError> {
        let mut channel = self.open_exec(command).await?;
        let mut output = ExecOutput { code: -1, ..ExecOutput::default() };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => output.code = i32::try_from(exit_status).unwrap_or(-1),
                ChannelMsg::Failure => {
                    return Err(SessionError::new(SessionErrorKind::ExecRefused, "The server refused to run the command"))
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        if self.handle.is_closed() && output.code == -1 {
            return Err(self.lost());
        }
        output.stdout = String::from_utf8_lossy(&stdout).into_owned();
        output.stderr = String::from_utf8_lossy(&stderr).into_owned();
        Ok(output)
    }

    async fn exec_streamed(&self, command: &str, on_stdout: ChunkFn<'_>) -> Result<i32, SessionError> {
        let mut channel = self.open_exec(command).await?;
        let mut code = -1;
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    if on_stdout(&data).is_break() {
                        let _ = channel.close().await;
                        return Ok(code);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => code = i32::try_from(exit_status).unwrap_or(-1),
                ChannelMsg::Failure => {
                    return Err(SessionError::new(SessionErrorKind::ExecRefused, "The server refused to run the command"))
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        if self.handle.is_closed() && code == -1 {
            return Err(self.lost());
        }
        Ok(code)
    }

    async fn stat(&self, path: &str) -> Result<FileAttrs, SessionError> {
        let attrs = self.sftp.stat(path.to_string()).await.map_err(sftp_error)?;
        Ok(file_attrs(&attrs.attrs))
    }

    async fn read_dir(&self, path: &str) -> Result<Vec<DirItem>, SessionError> {
        let mut items = Vec::new();
        self.read_dir_batched(path, &mut |batch| {
            items.extend(batch);
            ControlFlow::Continue(())
        })
        .await?;
        Ok(items)
    }

    async fn read_dir_batched(&self, path: &str, on_batch: BatchFn<'_>) -> Result<(), SessionError> {
        let handle = self.sftp.opendir(path.to_string()).await.map_err(sftp_error)?.handle;
        loop {
            match self.sftp.readdir(handle.clone()).await {
                Ok(name) => {
                    let batch: Vec<DirItem> = name
                        .files
                        .into_iter()
                        .filter_map(|file| {
                            let filename = file.filename;
                            (filename != "." && filename != "..")
                                .then(|| DirItem { filename, attrs: file_attrs(&file.attrs) })
                        })
                        .collect();
                    if on_batch(batch).is_break() {
                        break;
                    }
                }
                Err(error) if is_eof(&error) => break,
                Err(error) => {
                    self.close_handle(handle).await;
                    return Err(sftp_error(error));
                }
            }
        }
        self.close_handle(handle).await;
        Ok(())
    }

    async fn mkdir(&self, path: &str) -> Result<(), SessionError> {
        self.sftp.mkdir(path.to_string(), FileAttributes::empty()).await.map(|_| ()).map_err(sftp_error)
    }

    async fn rmdir(&self, path: &str) -> Result<(), SessionError> {
        self.sftp.rmdir(path.to_string()).await.map(|_| ()).map_err(sftp_error)
    }

    async fn unlink(&self, path: &str) -> Result<(), SessionError> {
        self.sftp.remove(path.to_string()).await.map(|_| ()).map_err(sftp_error)
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), SessionError> {
        self.sftp.rename(from.to_string(), to.to_string()).await.map(|_| ()).map_err(sftp_error)
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, SessionError> {
        let handle = self
            .sftp
            .open(path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(sftp_error)?
            .handle;
        let mut content = Vec::new();
        loop {
            match self.sftp.read(handle.clone(), content.len() as u64, READ_CHUNK).await {
                Ok(data) if data.data.is_empty() => break,
                Ok(data) => content.extend_from_slice(&data.data),
                Err(error) if is_eof(&error) => break,
                Err(error) => {
                    self.close_handle(handle).await;
                    return Err(sftp_error(error));
                }
            }
        }
        self.close_handle(handle).await;
        Ok(content)
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), SessionError> {
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
        let handle = self.sftp.open(path.to_string(), flags, FileAttributes::empty()).await.map_err(sftp_error)?.handle;
        let mut offset = 0usize;
        for chunk in data.chunks(WRITE_CHUNK) {
            if let Err(error) = self.sftp.write(handle.clone(), offset as u64, chunk.to_vec()).await {
                self.close_handle(handle).await;
                return Err(sftp_error(error));
            }
            offset += chunk.len();
        }
        self.sftp.close(handle).await.map(|_| ()).map_err(sftp_error)
    }

    async fn set_times(&self, path: &str, atime_secs: u64, mtime_secs: u64) -> Result<(), SessionError> {
        let attrs = FileAttributes {
            atime: Some(u32::try_from(atime_secs).unwrap_or(u32::MAX)),
            mtime: Some(u32::try_from(mtime_secs).unwrap_or(u32::MAX)),
            ..FileAttributes::empty()
        };
        self.sftp.setstat(path.to_string(), attrs).await.map(|_| ()).map_err(sftp_error)
    }

    async fn download(&self, remote_path: &str, local_path: &Path, on_progress: ProgressFn<'_>) -> Result<(), SessionError> {
        let handle = self
            .sftp
            .open(remote_path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(sftp_error)?
            .handle;
        let result = self.download_open(&handle, local_path, on_progress).await;
        self.close_handle(handle).await;
        result
    }
}

impl SshSession {
    /// Up to `length` bytes of a remote file from `start`, fewer only when the
    /// file ends first. Reads are pipelined ([`READS_IN_FLIGHT`] outstanding)
    /// and a short reply is completed before moving on, so the bytes come
    /// back in order without gaps.
    pub async fn read_range(&self, path: &str, start: u64, length: u64) -> Result<Vec<u8>, SessionError> {
        let handle = self
            .sftp
            .open(path.to_string(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(sftp_error)?
            .handle;
        let result = self.read_range_open(&handle, start, length).await;
        self.close_handle(handle).await;
        result
    }

    async fn read_range_open(&self, handle: &SftpHandle, start: u64, length: u64) -> Result<Vec<u8>, SessionError> {
        let end = start.saturating_add(length);
        let read_at = |offset: u64| {
            let wanted = u32::try_from((end - offset).min(u64::from(READ_CHUNK))).unwrap_or(READ_CHUNK);
            let request = self.sftp.read(handle.clone(), offset, wanted);
            async move { (offset, wanted, request.await) }
        };
        let mut pending = FuturesOrdered::new();
        let mut next_offset = start;
        while pending.len() < READS_IN_FLIGHT && next_offset < end {
            pending.push_back(read_at(next_offset));
            next_offset += u64::from(READ_CHUNK);
        }
        let mut collected: Vec<u8> = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
        let mut reached_eof = false;
        while let Some((offset, wanted, reply)) = pending.next().await {
            let mut data = match reply {
                Ok(data) if !data.data.is_empty() => data.data,
                Ok(_) => {
                    reached_eof = true;
                    continue;
                }
                Err(error) if is_eof(&error) => {
                    reached_eof = true;
                    continue;
                }
                Err(error) => return Err(sftp_error(error)),
            };
            let mut position = offset;
            loop {
                collected.extend_from_slice(&data);
                position += data.len() as u64;
                if position >= offset + u64::from(wanted) {
                    break;
                }
                match self.sftp.read(handle.clone(), position, u32::try_from(offset + u64::from(wanted) - position).unwrap_or(READ_CHUNK)).await {
                    Ok(more) if !more.data.is_empty() => data = more.data,
                    Ok(_) => break,
                    Err(error) if is_eof(&error) => {
                        reached_eof = true;
                        break;
                    }
                    Err(error) => return Err(sftp_error(error)),
                }
            }
            if !reached_eof && next_offset < end {
                pending.push_back(read_at(next_offset));
                next_offset += u64::from(READ_CHUNK);
            }
        }
        Ok(collected)
    }

    /// Copies a local file to `remote_path`, creating or truncating it.
    pub async fn upload_file(&self, local_path: &Path, remote_path: &str) -> Result<(), SessionError> {
        use tokio::io::AsyncReadExt;
        let mut file = tokio::fs::File::open(local_path).await.map_err(local_error)?;
        let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
        let handle = self.sftp.open(remote_path.to_string(), flags, FileAttributes::empty()).await.map_err(sftp_error)?.handle;
        let mut buffer = vec![0u8; WRITE_CHUNK];
        let mut offset = 0u64;
        loop {
            let read = match file.read(&mut buffer).await {
                Ok(read) => read,
                Err(error) => {
                    self.close_handle(handle).await;
                    return Err(local_error(error));
                }
            };
            if read == 0 {
                break;
            }
            if let Err(error) = self.sftp.write(handle.clone(), offset, buffer[..read].to_vec()).await {
                self.close_handle(handle).await;
                return Err(sftp_error(error));
            }
            offset += read as u64;
        }
        self.sftp.close(handle).await.map(|_| ()).map_err(sftp_error)
    }

    /// Pipelined read of an open remote file: up to [`READS_IN_FLIGHT`] reads
    /// outstanding, written to disk in order. A short read is completed
    /// before moving on, so the file is written without gaps.
    async fn download_open(&self, handle: &SftpHandle, local_path: &Path, on_progress: ProgressFn<'_>) -> Result<(), SessionError> {
        let size = self.sftp.fstat(handle.clone()).await.map_err(sftp_error)?.attrs.size.unwrap_or(0);
        let mut file = tokio::fs::File::create(local_path).await.map_err(local_error)?;
        let read_at = |offset: u64| {
            let request = self.sftp.read(handle.clone(), offset, READ_CHUNK);
            async move { (offset, request.await) }
        };
        let mut pending = FuturesOrdered::new();
        let mut next_offset = 0u64;
        // Keep asking past the stat'd size until the server reports EOF, in
        // case the file grew since the stat.
        let mut reached_eof = false;
        while pending.len() < READS_IN_FLIGHT && next_offset < size.max(1) {
            pending.push_back(read_at(next_offset));
            next_offset += u64::from(READ_CHUNK);
        }
        let mut written = 0u64;
        while let Some((offset, reply)) = pending.next().await {
            let mut data = match reply {
                Ok(data) if !data.data.is_empty() => data.data,
                Ok(_) => {
                    reached_eof = true;
                    continue;
                }
                Err(error) if is_eof(&error) => {
                    reached_eof = true;
                    continue;
                }
                Err(error) => return Err(sftp_error(error)),
            };
            let mut position = offset;
            loop {
                file.seek(std::io::SeekFrom::Start(position)).await.map_err(local_error)?;
                file.write_all(&data).await.map_err(local_error)?;
                position += data.len() as u64;
                written = written.max(position);
                let wanted_end = offset + u64::from(READ_CHUNK);
                if data.is_empty() || position >= wanted_end {
                    break;
                }
                // Short read: fetch the rest of this chunk before going on.
                match self.sftp.read(handle.clone(), position, u32::try_from(wanted_end - position).unwrap_or(READ_CHUNK)).await {
                    Ok(more) if !more.data.is_empty() => data = more.data,
                    Ok(_) => break,
                    Err(error) if is_eof(&error) => {
                        reached_eof = true;
                        break;
                    }
                    Err(error) => return Err(sftp_error(error)),
                }
            }
            if on_progress(written).is_break() {
                return Err(SessionError::new(SessionErrorKind::Canceled, "Download canceled"));
            }
            if !reached_eof {
                pending.push_back(read_at(next_offset));
                next_offset += u64::from(READ_CHUNK);
            }
        }
        file.flush().await.map_err(local_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_connection_record_reads_as_a_target_with_defaults() {
        let target = SshTarget::from_connection(&json!({
            "type": "sftp",
            "sftp": { "host": "nas.local", "username": "admin", "password": "  secret  " }
        }))
        .unwrap();
        assert_eq!(target.port, 22);
        assert_eq!(target.password.as_deref(), Some("secret"));
        assert_eq!(target.key_path, None);
    }

    #[test]
    fn only_sftp_connections_with_a_host_are_targets() {
        assert!(SshTarget::from_connection(&json!({ "type": "smb", "sftp": { "host": "nas.local" } })).is_none());
        assert!(SshTarget::from_connection(&json!({ "type": "sftp", "sftp": { "host": "" } })).is_none());
    }

    #[test]
    fn the_debug_form_never_shows_the_password() {
        let target = SshTarget::from_connection(&json!({
            "type": "sftp",
            "sftp": { "host": "nas.local", "port": 2222, "username": "admin", "password": "hunter2" }
        }))
        .unwrap();
        assert_eq!(target.port, 2222);
        assert!(!format!("{target:?}").contains("hunter2"));
    }

    #[test]
    fn a_tilde_key_path_expands_under_the_home_folder() {
        let expanded = expand_key_path("~/.ssh/id_ed25519");
        assert!(expanded.ends_with(".ssh/id_ed25519") || expanded.ends_with(".ssh\\id_ed25519"));
        assert!(!expanded.to_string_lossy().starts_with('~'));
        assert_eq!(expand_key_path("C:/keys/id"), PathBuf::from("C:/keys/id"));
    }

    #[test]
    fn the_host_key_changed_message_matches_the_electron_text() {
        assert_eq!(
            host_key_changed_message("nas.local", "SHA256:old", "SHA256:new"),
            "The host key for nas.local changed. It may be a different machine. Expected SHA256:old, got SHA256:new. \
             If you re-installed or replaced the NAS, forget the saved key for this host and reconnect."
        );
    }
}
