//! Connection setup: everything the renderer does with a connection that is
//! not saved yet (the connection editor's Test button, its remote-folder
//! picker, and the scan of the user's OpenSSH config). Mirrors the `ssh:test`,
//! `ssh:list-dir`, `ssh:mkdir` and `ssh:scan-configs` handlers of
//! `electron/main.js`.
//!
//! Every operation here takes a candidate connection (`cfg`, the flat object
//! the renderer sends: `{ host, port, username, password?, keyPath?,
//! remotePath? }`), opens a short-lived connection of its own through a
//! [`SetupConnector`], does one thing and always closes the connection again,
//! whatever the outcome. None of them touches the browse pool.
//!
//! The replies are the JSON values the Electron handlers return, key for key.
//! A failure is `{ ok: false, error }` with the message the Electron build
//! shows; nothing here throws or panics on bad input.

pub(crate) mod commands;
pub mod dir;
pub mod ssh_config;
pub mod ssh_test;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::remote::ssh::{ConnectFailure, SshTarget};
use crate::remote::RemoteSession;

/// How long a setup connection may take to be ready (`readyTimeout`).
pub const SETUP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The message a connection that never became ready fails with
/// (ssh2's own wording, also what the russh connection reports).
pub const HANDSHAKE_TIMEOUT_MESSAGE: &str = "Timed out while waiting for handshake";

/// `code` of a failure caused by a pinned host key that no longer matches.
pub const HOST_KEY_CHANGED: &str = "HOST_KEY_CHANGED";

/// `code` of a failure caused by an unreadable private key file.
pub const KEY_READ_FAILED: &str = "KEY_READ_FAILED";

/// Opens and closes the short-lived connections of this module. The real one
/// enforces the pinned host keys exactly as the browse pool does (a new host
/// is pinned on first use, a changed key refuses the connection); the
/// acceptance tests use a fake.
pub trait SetupConnector: Send + Sync {
    type Session: RemoteSession;

    /// Connects and logs in. A failure carries the message the Electron
    /// build reports (`Cannot read key file: ...`, the host-key-changed text
    /// of [`crate::remote::ssh::host_key_changed_message`], the transport's
    /// own message).
    fn connect(&self, target: &SshTarget) -> impl Future<Output = Result<Arc<Self::Session>, ConnectFailure>> + Send;

    /// Hangs the connection up. Best effort, never fails.
    fn close(&self, session: Arc<Self::Session>) -> impl Future<Output = ()> + Send;
}

/// `validateCfg`: checks a candidate connection, in this order, and returns
/// the first failure's message:
///
/// 1. not a JSON object (null, an array, a string, a number):
///    `cfg must be a plain object`
/// 2. `host` not a string, or blank after trimming:
///    `cfg.host must be a non-empty string`
/// 3. `port` (read as `Number(port)`: a number or a numeric string) not a whole
///    number from 1 to 65535, absent, null or non-numeric included:
///    `cfg.port must be an integer between 1 and 65535`
/// 4. `username` not a string, or blank after trimming:
///    `cfg.username must be a non-empty string`
///
/// On success returns the target to connect to: `host` and `username` as
/// given (not trimmed), the port as a number, `password` trimmed (`None` when
/// absent, not a string or blank) and `keyPath` as given (`None` when absent
/// or empty). The key file itself is read by the connector.
pub fn target_from_cfg(cfg: &Value) -> Result<SshTarget, String> {
    let Some(fields) = cfg.as_object() else {
        return Err("cfg must be a plain object".to_string());
    };
    let non_blank = |field: &str| fields.get(field).and_then(Value::as_str).filter(|text| !text.trim().is_empty());
    let host = non_blank("host").ok_or("cfg.host must be a non-empty string")?;
    let port = port_from(fields.get("port")).ok_or("cfg.port must be an integer between 1 and 65535")?;
    let username = non_blank("username").ok_or("cfg.username must be a non-empty string")?;
    let password = fields
        .get("password")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|password| !password.is_empty())
        .map(str::to_string);
    let key_path = fields.get("keyPath").and_then(Value::as_str).filter(|path| !path.is_empty()).map(str::to_string);
    Ok(SshTarget { host: host.to_string(), port, username: username.to_string(), password, key_path })
}

/// `Number(port)` kept to a whole number of 1 to 65535.
fn port_from(port: Option<&Value>) -> Option<u16> {
    let number = match port? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if number.fract() != 0.0 || !(1.0..=65535.0).contains(&number) {
        return None;
    }
    Some(number as u16)
}

/// The `code` the renderer is given for a failed connection, found from the
/// failure's message: [`HOST_KEY_CHANGED`] for the text of
/// [`crate::remote::ssh::host_key_changed_message`] (it starts with
/// `The host key for ` and contains ` changed. `), [`KEY_READ_FAILED`] for a
/// message starting with `Cannot read key file:`, `None` for anything else.
pub fn failure_code(message: &str) -> Option<&'static str> {
    if message.starts_with("The host key for ") && message.contains(" changed. ") {
        Some(HOST_KEY_CHANGED)
    } else if message.starts_with("Cannot read key file:") {
        Some(KEY_READ_FAILED)
    } else {
        None
    }
}

/// Connects through `connector`, giving up after `timeout` with a
/// [`ConnectFailure`] whose message is [`HANDSHAKE_TIMEOUT_MESSAGE`] (and no
/// io kind). A connection that completes after the deadline is dropped, never
/// returned. Production passes [`SETUP_CONNECT_TIMEOUT`].
pub async fn connect_within<C: SetupConnector>(
    connector: &C,
    target: &SshTarget,
    timeout: Duration,
) -> Result<Arc<C::Session>, ConnectFailure> {
    match tokio::time::timeout(timeout, connector.connect(target)).await {
        Ok(outcome) => outcome,
        Err(_) => Err(ConnectFailure { message: HANDSHAKE_TIMEOUT_MESSAGE.to_string(), io_kind: None }),
    }
}
