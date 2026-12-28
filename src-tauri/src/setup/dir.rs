//! `ssh:list-dir` and `ssh:mkdir`: the remote-folder picker of the connection
//! editor, which browses a connection that is not saved yet.

use std::time::Duration;

use serde_json::Value;

use super::SetupConnector;

/// Lists one folder of the candidate `cfg`'s NAS.
///
/// The folder is `cfg.remotePath`, or `/` when that is absent, null or empty. A folder that is not a safe absolute POSIX path (see
/// [`crate::config::validate_remote_path`]) is refused with
/// `{ ok: false, error: "Invalid remote path" }` before any connection is
/// made. `cfg` itself is checked first with [`super::target_from_cfg`]
/// (`{ ok: false, error }` with its message).
///
/// Success is `{ ok: true, entries: [{ name, type }] }` where `type` is
/// `"dir"` when the entry's mode bits (`mode & 0o170000`) are a directory
/// (`0o040000`) and `"file"` otherwise (a missing mode is a file), entries
/// whose name starts with `.` are left out, directories come before files and
/// each group is in [`crate::remote::listing::compare_names`] order.
///
/// A failed connection or a failed read replies `{ ok: false, error }` with
/// the message verbatim (no `code`). The connection is closed on every path
/// that opened it.
pub async fn list_dir<C: SetupConnector>(connector: &C, cfg: &Value, timeout: Duration) -> Value {
    let _ = (connector, cfg, timeout);
    todo!("setup::dir::list_dir")
}

/// Creates one folder, `dir_path`, on the candidate `cfg`'s NAS (one level:
/// the parent must exist).
///
/// Checks, in this order, each replying `{ ok: false, error }` before any
/// connection is made:
///
/// 1. `dir_path` not a string or empty: `Invalid path`
/// 2. `dir_path` not a safe absolute POSIX path
///    ([`crate::config::validate_remote_path`]): `Invalid remote path`
/// 3. `cfg` fails [`super::target_from_cfg`]: its message
///
/// Then `{ ok: true }` when the folder was created. A failed connection or a
/// failed `mkdir` (already exists, parent missing, permission denied) replies
/// `{ ok: false, error }` with the message verbatim. The connection is closed
/// on every path that opened it.
pub async fn make_dir<C: SetupConnector>(connector: &C, cfg: &Value, dir_path: &Value, timeout: Duration) -> Value {
    let _ = (connector, cfg, dir_path, timeout);
    todo!("setup::dir::make_dir")
}
