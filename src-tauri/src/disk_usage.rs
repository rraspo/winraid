//! `remote:disk-usage`: free space of the NAS volume behind a connection's
//! folder, from `df` over SSH exec.

use std::time::Duration;

use serde::Serialize;

use crate::remote::{RemoteError, RemoteSession};

/// How long `df` may run before the call gives up.
pub const DF_TIMEOUT: Duration = Duration::from_secs(60);

/// `{ total, used, free }` in bytes (the handler adds `ok: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiskUsage {
    pub total: u64,
    pub used: u64,
    pub free: u64,
}

/// Reads the volume holding `remote_path` (the connection's root folder; an
/// empty one means `/`).
///
/// - Runs exactly `df -P -k -- <path>` with the path quoted by
///   [`crate::remote::shell_quote::sh_quote`]; a path that cannot be quoted
///   (a control character) fails with that error's message and nothing is run.
///   The command's exit status is not looked at; only its output is.
/// - Output lines are trimmed and empty ones dropped; the last line is the
///   data line, split on runs of whitespace into columns `Filesystem
///   1024-blocks Used Available Capacity Mounted-on`.
/// - No lines at all: `Empty df output`. Fewer than 5 columns: `Unexpected df
///   output format`. A size column that does not start with digits (read like
///   JavaScript's `parseInt(text, 10)`): `Could not parse df output`.
/// - Otherwise `total`, `used` and `free` are columns 2, 3 and 4 times 1024.
/// - A failed exec fails with the session's message (an exec-less connection
///   included). Running longer than [`DF_TIMEOUT`] fails with `SSH exec timed
///   out after 60000ms: <command>`.
pub async fn remote_disk_usage<S: RemoteSession>(session: &S, remote_path: &str) -> Result<DiskUsage, RemoteError> {
    let _ = (session, remote_path);
    todo!("disk_usage::remote_disk_usage")
}
