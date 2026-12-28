//! The SMB backend (`electron/backends/smb.js`): a copy to a UNC path
//! through `std::fs`, after authenticating the share with `net use`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::desktop::logger::LogLevel;

use super::backend::{AbortSignal, Backend, ProgressFn, TransferOptions, TransferOutcome};
use super::duplicate_names::find_available_rel_path;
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
    pub fn from_connection(connection: &Value) -> Option<SmbTarget> {
        if connection.get("type").and_then(Value::as_str) != Some("smb") {
            return None;
        }
        let smb = connection.get("smb")?;
        let text = |field: &str| smb.get(field).and_then(Value::as_str).unwrap_or_default().to_string();
        let (host, share) = (text("host"), text("share"));
        if host.is_empty() || share.is_empty() {
            return None;
        }
        Some(SmbTarget { host, share, username: text("username"), password: text("password"), remote_path: text("remotePath") })
    }
}

/// `\\host\share`.
pub fn unc_share(host: &str, share: &str) -> String {
    format!("\\\\{host}\\{share}")
}

/// The folders and file name of `remote_base` joined with `rel_path` under
/// the share, both written with either slash: repeated separators collapse
/// and `.` and `..` resolve (a `..` never climbs above the share's root).
fn destination_segments(remote_base: &str, rel_path: &str) -> Vec<String> {
    let mut segments: Vec<String> = Vec::new();
    for segment in remote_base.split(['\\', '/']).chain(rel_path.split(['\\', '/'])) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other.to_string()),
        }
    }
    segments
}

/// `win32.join(uncShare, win32.join(remoteBase, rel))` with the slashes of
/// `rel` turned into backslashes: `\\nas.local\media` + `/inbox` +
/// `show/a.mkv` is `\\nas.local\media\inbox\show\a.mkv`.
pub fn destination_path(unc_share: &str, remote_base: &str, rel_path: &str) -> String {
    let segments = destination_segments(remote_base, rel_path);
    if segments.is_empty() {
        return unc_share.to_string();
    }
    format!("{}\\{}", unc_share.trim_end_matches('\\'), segments.join("\\"))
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

/// How long `net use` may take.
const NET_USE_TIMEOUT: Duration = Duration::from_secs(8);

/// The real `net use`.
pub struct NetUse {
    log: LogFn,
}

impl NetUse {
    pub fn new(log: LogFn) -> NetUse {
        NetUse { log }
    }
}

/// Windows' "already connected" status (`System error 85`).
fn already_connected(stderr: &str) -> bool {
    stderr.contains("System error 85")
}

impl ShareAuth for NetUse {
    fn net_use(&self, unc_share: &str, username: &str, password: &str) -> Result<(), TransferError> {
        use std::process::{Command, Stdio};

        // An explicit argument list: no shell, so nothing in the credentials
        // can cross an argument boundary.
        let mut command = Command::new("net");
        command
            .args(["use", unc_share, &format!("/user:{username}"), password, "/persistent:no"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|error| TransferError::message(format!("net use could not start: {error}")))?;

        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() >= NET_USE_TIMEOUT => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(TransferError::os("ETIMEDOUT", "net use timed out"));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(error) => return Err(TransferError::message(format!("net use failed: {error}"))),
            }
        };
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let mut bytes = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut bytes);
            stderr = String::from_utf8_lossy(&bytes).into_owned();
        }
        if status.success() {
            (self.log)(LogLevel::Info, &format!("SMB authenticated to {unc_share}"));
        } else if !already_connected(&stderr) {
            let detail = match stderr.trim() {
                "" => format!("exit code {}", status.code().map_or_else(|| "unknown".to_string(), |code| code.to_string())),
                text => text.to_string(),
            };
            (self.log)(LogLevel::Warn, &format!("net use warning: {detail}"));
        }
        Ok(())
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

/// Bytes moved per read and write of a copy.
const COPY_CHUNK: usize = 1024 * 1024;

impl SmbBackend {
    pub fn new(target: SmbTarget, auth: Arc<dyn ShareAuth>, root: ShareRoot, log: LogFn) -> SmbBackend {
        SmbBackend { target, auth, root, log }
    }

    /// The destination of `rel_path` under `remote_base` on this machine.
    fn destination(&self, remote_base: &str, rel_path: &str) -> PathBuf {
        match &self.root {
            ShareRoot::Unc => {
                let share = unc_share(&self.target.host, &self.target.share);
                PathBuf::from(destination_path(&share, remote_base, rel_path))
            }
            ShareRoot::Directory(directory) => {
                destination_segments(remote_base, rel_path).iter().fold(directory.clone(), |path, segment| path.join(segment))
            }
        }
    }

    fn log_info(&self, message: &str) {
        (self.log)(LogLevel::Info, message);
    }

    /// Streams `source` into `destination`, reporting the bytes written, and
    /// stops at once when the signal aborts.
    async fn copy_with_progress(
        &self,
        source: &str,
        destination: &PathBuf,
        total: u64,
        on_progress: ProgressFn<'_>,
        signal: &AbortSignal,
    ) -> Result<(), TransferError> {
        let mut reader = tokio::fs::File::open(source).await.map_err(|error| TransferError::local_io(source, &error))?;
        let mut writer = tokio::fs::File::create(destination).await.map_err(|error| TransferError::remote_io(&error))?;
        let mut buffer = vec![0u8; COPY_CHUNK];
        let mut transferred = 0u64;
        loop {
            let step = async {
                let read = reader.read(&mut buffer).await.map_err(|error| TransferError::local_io(source, &error))?;
                if read == 0 {
                    return Ok(None);
                }
                writer.write_all(&buffer[..read]).await.map_err(|error| TransferError::remote_io(&error))?;
                Ok::<_, TransferError>(Some(read as u64))
            };
            let moved = tokio::select! {
                biased;
                () = signal.aborted() => return Err(TransferError::aborted()),
                moved = step => moved?,
            };
            match moved {
                Some(bytes) => {
                    transferred += bytes;
                    on_progress(transferred, total);
                }
                None => break,
            }
        }
        writer.flush().await.map_err(|error| TransferError::remote_io(&error))?;
        // Sent to the share before the times are set on it.
        writer.sync_all().await.map_err(|error| TransferError::remote_io(&error))?;
        if total == 0 {
            on_progress(0, 0);
        }
        Ok(())
    }
}

/// Copies the source's times onto the destination.
fn copy_times(source: &std::fs::Metadata, destination: &std::path::Path) -> std::io::Result<()> {
    let mut times = std::fs::FileTimes::new();
    if let Ok(accessed) = source.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = source.modified() {
        times = times.set_modified(modified);
    }
    std::fs::OpenOptions::new().write(true).open(destination)?.set_times(times)
}

impl Backend for SmbBackend {
    async fn transfer(
        &self,
        job: &Job,
        on_progress: ProgressFn<'_>,
        options: TransferOptions,
    ) -> Result<TransferOutcome, TransferError> {
        if options.signal.is_aborted() {
            return Err(TransferError::aborted());
        }
        let share = unc_share(&self.target.host, &self.target.share);

        // Authenticate if credentials are supplied. `net use` caches them
        // for the session, so later calls are cheap. A failure is logged and
        // the copy goes on: it fails with the real error if the login is bad.
        if !self.target.username.is_empty() {
            let auth = self.auth.clone();
            let (share_name, username, password) = (share.clone(), self.target.username.clone(), self.target.password.clone());
            let authenticated = tokio::task::spawn_blocking(move || auth.net_use(&share_name, &username, &password)).await;
            match authenticated {
                Ok(Ok(())) => {}
                Ok(Err(error)) => self.log_warn(&format!("net use failed: {}", error.message)),
                Err(error) => self.log_warn(&format!("net use failed: {error}")),
            }
        }

        let remote_base = job.remote_dest.as_deref().unwrap_or(&self.target.remote_path);
        // A persisted target means this job already began a copy there:
        // whatever sits at that path is ours to resume, not a foreign duplicate.
        let attempted = job.target_rel_path.is_some();
        let mut target_rel = job.target_rel_path.clone().unwrap_or_else(|| job.rel_path.clone());
        let mut destination = self.destination(remote_base, &target_rel);

        // The source is read once: its size serves the skip check and the
        // copy, its times the preserved timestamps.
        let local_metadata = tokio::fs::metadata(&job.src_path).await.map_err(|error| TransferError::local_io(&job.src_path, &error))?;
        let local_size = local_metadata.len();

        if let Ok(remote_metadata) = tokio::fs::metadata(&destination).await {
            if attempted || !options.protect_preexisting {
                // Skip only when the destination already holds a same-size
                // copy. Existence alone is not proof of a completed transfer:
                // a truncated leftover from an aborted copy would otherwise
                // count as done. Size equality is the integrity rule.
                if remote_metadata.len() == local_size {
                    self.log_info(&format!("SMB skip (already transferred): {} \u{2192} {}", job.filename, destination.display()));
                    return Ok(TransferOutcome { skipped: true, ..TransferOutcome::default() });
                }
                self.log_info(&format!(
                    "SMB size mismatch, re-copying: {} (local {local_size} vs remote {})",
                    job.filename,
                    remote_metadata.len()
                ));
            } else if options.rename_duplicates {
                // Fresh job on a delete-local connection: the destination
                // file is not ours, regardless of size. Land next to it under
                // a free `name (n).ext`.
                target_rel = find_available_rel_path(&target_rel, |candidate| {
                    let path = self.destination(remote_base, &candidate);
                    async move { tokio::fs::metadata(path).await.is_ok() }
                })
                .await?;
                destination = self.destination(remote_base, &target_rel);
                self.log_info(&format!("SMB duplicate name, copying as: {target_rel}"));
            } else {
                self.log_info(&format!("SMB duplicate name conflict (not copying): {} \u{2192} {}", job.filename, destination.display()));
                return Ok(TransferOutcome { conflict: true, ..TransferOutcome::default() });
            }
        }

        (options.on_upload_start)(&target_rel);
        if let Some(folder) = destination.parent() {
            tokio::fs::create_dir_all(folder).await.map_err(|error| TransferError::remote_io(&error))?;
        }

        self.copy_with_progress(&job.src_path, &destination, local_size, on_progress, &options.signal).await?;

        // The stream copy otherwise leaves the destination with the OS's
        // "now" as its times.
        let times_destination = destination.clone();
        let times_source = local_metadata;
        let copied = tokio::task::spawn_blocking(move || copy_times(&times_source, &times_destination)).await;
        match copied {
            Ok(Ok(())) => {}
            Ok(Err(error)) => self.log_warn(&format!("SMB utimes failed for {}: {error}", destination.display())),
            Err(error) => self.log_warn(&format!("SMB utimes failed for {}: {error}", destination.display())),
        }

        self.log_info(&format!("SMB transfer complete: {} \u{2192} {}", job.filename, destination.display()));
        let renamed_to = (target_rel != job.rel_path).then_some(target_rel);
        Ok(TransferOutcome { renamed_to, ..TransferOutcome::default() })
    }
}

impl SmbBackend {
    fn log_warn(&self, message: &str) {
        (self.log)(LogLevel::Warn, message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dot_dot_never_climbs_above_the_share_root() {
        assert_eq!(destination_path("\\\\nas\\media", "/photos", "../../../etc/a.jpg"), "\\\\nas\\media\\etc\\a.jpg");
    }

    #[test]
    fn an_empty_base_and_rel_path_is_the_share_itself() {
        assert_eq!(destination_path("\\\\nas\\media", "", ""), "\\\\nas\\media");
    }

    #[test]
    fn net_use_is_not_an_error_when_windows_says_the_share_is_already_connected() {
        assert!(already_connected("System error 85 has occurred.\nThe local device name is already in use."));
        assert!(!already_connected("System error 53 has occurred."));
    }
}
