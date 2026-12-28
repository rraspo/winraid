//! What a failed transfer carries and how the engine reads it: which errors
//! mean "the network went away, try again" and the short user-facing text of
//! the ones that do not (`isNetworkError` and `friendlyError` in
//! `electron/transfer/engine.js`).

/// A failure from a backend, shaped like the JS errors the engine inspects:
/// an optional string `code` (`ECONNRESET`, `ENOENT`, `ABORT_ERR`), an optional
/// numeric SFTP status (`2` no such file, `3` permission denied, `4` failure,
/// `11` already exists), the local path of a source-side failure and the
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferError {
    /// OS-style code such as `ECONNRESET`, `ENOENT`, `EACCES`, `ABORT_ERR`.
    pub code: Option<String>,
    /// SFTP status reply code, when the server answered with one.
    pub status: Option<u32>,
    /// Set when the error is about reading this local file.
    pub path: Option<String>,
    pub message: String,
}

impl TransferError {
    /// An error with only a message (`new Error(message)`).
    pub fn message(message: impl Into<String>) -> TransferError {
        TransferError { code: None, status: None, path: None, message: message.into() }
    }

    /// An error with an OS-style code (`Object.assign(new Error(m), { code })`).
    pub fn os(code: &str, message: impl Into<String>) -> TransferError {
        TransferError { code: Some(code.to_string()), status: None, path: None, message: message.into() }
    }

    /// An SFTP status reply from the server.
    pub fn sftp(status: u32, message: impl Into<String>) -> TransferError {
        TransferError { code: None, status: Some(status), path: None, message: message.into() }
    }

    /// A failure reading the local source at `path`, with its OS code.
    pub fn local(code: &str, path: &str, message: impl Into<String>) -> TransferError {
        TransferError {
            code: Some(code.to_string()),
            status: None,
            path: Some(path.to_string()),
            message: message.into(),
        }
    }

    /// A failure reading the local source at `path`, with the code Node
    /// reports for the OS error (`ENOENT`, `EACCES`, otherwise `EIO`).
    pub fn local_io(path: &str, error: &std::io::Error) -> TransferError {
        let code = match error.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            _ => "EIO",
        };
        TransferError::local(code, path, error.to_string())
    }

    /// A failure on the remote side of a copy (a share's file system), with
    /// the Node code of the OS error when it has one.
    pub fn remote_io(error: &std::io::Error) -> TransferError {
        use std::io::ErrorKind;
        let code = match error.kind() {
            ErrorKind::ConnectionReset => Some("ECONNRESET"),
            ErrorKind::ConnectionAborted => Some("ECONNABORTED"),
            ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
            ErrorKind::BrokenPipe => Some("EPIPE"),
            ErrorKind::TimedOut => Some("ETIMEDOUT"),
            ErrorKind::HostUnreachable => Some("EHOSTUNREACH"),
            ErrorKind::NetworkUnreachable => Some("ENETUNREACH"),
            ErrorKind::NetworkDown => Some("ENETDOWN"),
            ErrorKind::NotFound => Some("ENOENT"),
            ErrorKind::PermissionDenied => Some("EACCES"),
            _ => None,
        };
        match code {
            Some(code) => TransferError::os(code, error.to_string()),
            None => TransferError::message(error.to_string()),
        }
    }

    /// The error an aborted transfer rejects with: code `ABORT_ERR`, message
    /// `Transfer interrupted`.
    pub fn aborted() -> TransferError {
        TransferError::os("ABORT_ERR", "Transfer interrupted")
    }

    /// The error a lease's `lost` future resolves with: message
    /// `Connection lost`, or `Connection lost: <cause>` when the cause is
    /// known, with the code `ABORT_ERR` so it reads as a network failure
    /// whichever way it is inspected.
    pub fn connection_lost(cause: Option<&str>) -> TransferError {
        match cause {
            Some(cause) if !cause.is_empty() => TransferError::os("ABORT_ERR", format!("Connection lost: {cause}")),
            _ => TransferError::os("ABORT_ERR", "Connection lost"),
        }
    }
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TransferError {}

/// The message every login rejection is reduced to; one job's rejection fails
/// every pending job of that connection with it.
pub const AUTH_FAILED: &str = "Authentication failed";

/// Codes that mean the connection went away, not that the job is wrong:
/// `ABORT_ERR ECONNRESET ECONNREFUSED ECONNABORTED ETIMEDOUT EPIPE
/// EHOSTUNREACH EHOSTDOWN ENETUNREACH ENETDOWN ENOTFOUND EAI_AGAIN`.
pub const NETWORK_CODES: &[&str] = &[
    "ABORT_ERR",
    "ECONNRESET",
    "ECONNREFUSED",
    "ECONNABORTED",
    "ETIMEDOUT",
    "EPIPE",
    "EHOSTUNREACH",
    "EHOSTDOWN",
    "ENETUNREACH",
    "ENETDOWN",
    "ENOTFOUND",
    "EAI_AGAIN",
];

/// Message fragments that mean the connection went away: `Keepalive timeout`,
/// `Timed out while waiting for handshake`, `No response from server`,
/// `Not connected`, `Connection lost`, `Channel open failure`.
pub const NETWORK_MESSAGES: &[&str] = &[
    "Keepalive timeout",
    "Timed out while waiting for handshake",
    "No response from server",
    "Not connected",
    "Connection lost",
    "Channel open failure",
];

/// True when `error.code` is one of [`NETWORK_CODES`] or the message contains
/// one of [`NETWORK_MESSAGES`] (case-sensitive substring match). A network
/// error never fails a job: it is requeued (see the engine).
pub fn is_network_error(error: &TransferError) -> bool {
    if error.code.as_deref().is_some_and(|code| NETWORK_CODES.contains(&code)) {
        return true;
    }
    NETWORK_MESSAGES.iter().any(|fragment| error.message.contains(fragment))
}

/// The short message a failed job shows, in this order:
///
/// 1. code `ENOENT`, or a message starting `ENOENT`: `Source file not found`
/// 2. message exactly `No such file`: `Remote path not found`
/// 3. code `ECONNREFUSED` or a message containing it: `Connection refused`
/// 4. code `ETIMEDOUT`, or a message containing `timed out` or `ETIMEDOUT`:
///    `Connection timed out`
/// 5. a message containing `authentication failed` (any case) or
///    `All configured authentication methods failed`: [`AUTH_FAILED`]
/// 6. a message containing `Permission denied`: `Permission denied`
/// 7. otherwise the message as is, cut to 57 characters plus `…` (U+2026)
///    when longer than 60 characters.
pub fn friendly_error(error: &TransferError) -> String {
    let message = error.message.as_str();
    let code = error.code.as_deref();
    if code == Some("ENOENT") || message.starts_with("ENOENT") {
        return "Source file not found".to_string();
    }
    if message == "No such file" {
        return "Remote path not found".to_string();
    }
    if code == Some("ECONNREFUSED") || message.contains("ECONNREFUSED") {
        return "Connection refused".to_string();
    }
    if code == Some("ETIMEDOUT") || message.contains("timed out") || message.contains("ETIMEDOUT") {
        return "Connection timed out".to_string();
    }
    if message.to_lowercase().contains("authentication failed")
        || message.contains("All configured authentication methods failed")
    {
        return AUTH_FAILED.to_string();
    }
    if message.contains("Permission denied") {
        return "Permission denied".to_string();
    }
    // JS counts UTF-16 units; characters are the same for the text a user sees.
    if message.chars().count() > 60 {
        let kept: String = message.chars().take(57).collect();
        return format!("{kept}\u{2026}");
    }
    message.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn a_local_read_failure_carries_the_node_code_and_the_path() {
        let missing = TransferError::local_io("watch/a.mkv", &Error::from(ErrorKind::NotFound));
        assert_eq!((missing.code.as_deref(), missing.path.as_deref()), (Some("ENOENT"), Some("watch/a.mkv")));
        assert_eq!(TransferError::local_io("p", &Error::from(ErrorKind::PermissionDenied)).code.as_deref(), Some("EACCES"));
        assert_eq!(TransferError::local_io("p", &Error::from(ErrorKind::InvalidData)).code.as_deref(), Some("EIO"));
    }

    #[test]
    fn a_remote_file_system_failure_keeps_the_network_codes_the_engine_retries_on() {
        for (kind, code) in [(ErrorKind::ConnectionReset, "ECONNRESET"), (ErrorKind::BrokenPipe, "EPIPE"), (ErrorKind::TimedOut, "ETIMEDOUT")] {
            let error = TransferError::remote_io(&Error::from(kind));
            assert_eq!(error.code.as_deref(), Some(code));
            assert!(is_network_error(&error));
        }
        let other = TransferError::remote_io(&Error::from(ErrorKind::InvalidData));
        assert_eq!(other.code, None);
        assert!(!is_network_error(&other));
    }
}
