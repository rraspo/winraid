//! `remote:disk-usage`: free space of the NAS volume behind a connection's
//! folder, from `df` over SSH exec.

use std::time::Duration;

use serde::Serialize;

use crate::media::ffmpeg_host::exec_with_timeout;
use crate::remote::listing::parse_int_prefix;
use crate::remote::shell_quote::sh_quote;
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
    let folder = if remote_path.is_empty() { "/" } else { remote_path };
    let command = format!("df -P -k -- {}", sh_quote(folder).map_err(|error| RemoteError::Refused(error.to_string()))?);
    let output = exec_with_timeout(session, &command, DF_TIMEOUT).await?;

    let last_line = output.stdout.lines().map(str::trim).rfind(|line| !line.is_empty());
    let Some(data_line) = last_line else {
        return Err(RemoteError::Refused("Empty df output".to_string()));
    };
    let columns: Vec<&str> = data_line.split_whitespace().collect();
    if columns.len() < 5 {
        return Err(RemoteError::Refused("Unexpected df output format".to_string()));
    }
    let kibibytes = |column: &str| parse_int_prefix(column).and_then(|number| u64::try_from(number).ok());
    match (kibibytes(columns[1]), kibibytes(columns[2]), kibibytes(columns[3])) {
        (Some(total), Some(used), Some(free)) => {
            Ok(DiskUsage {
                total: total.saturating_mul(1024),
                used: used.saturating_mul(1024),
                free: free.saturating_mul(1024),
            })
        }
        _ => Err(RemoteError::Refused("Could not parse df output".to_string())),
    }
}
