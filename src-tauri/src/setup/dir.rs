//! `ssh:list-dir` and `ssh:mkdir`: the remote-folder picker of the connection
//! editor, which browses a connection that is not saved yet.

use std::time::Duration;

use serde_json::{json, Value};

use super::{connect_within, target_from_cfg, SetupConnector};
use crate::config::validate_remote_path;
use crate::remote::listing::compare_names;
use crate::remote::{DirItem, RemoteSession, S_IFDIR, S_IFMT};

const INVALID_REMOTE_PATH: &str = "Invalid remote path";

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
    let target = match target_from_cfg(cfg) {
        Ok(target) => target,
        Err(message) => return failure(message),
    };
    let folder = match cfg.get("remotePath") {
        None | Some(Value::Null) => "/",
        Some(Value::String(path)) if path.is_empty() => "/",
        Some(path) if validate_remote_path(path) => path.as_str().unwrap_or("/"),
        Some(_) => return failure(INVALID_REMOTE_PATH),
    };
    let session = match connect_within(connector, &target, timeout).await {
        Ok(session) => session,
        Err(connect_failure) => return failure(connect_failure.message),
    };
    let reply = match session.read_dir(folder).await {
        Ok(items) => json!({ "ok": true, "entries": entries_of(items) }),
        Err(error) => failure(error.message),
    };
    connector.close(session).await;
    reply
}

fn failure(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

/// Visible entries, directories first, each group in the browser's name order.
fn entries_of(items: Vec<DirItem>) -> Vec<Value> {
    let mut entries: Vec<(String, bool)> = items
        .into_iter()
        .filter(|item| !item.filename.starts_with('.'))
        .map(|item| {
            let is_dir = item.attrs.mode.unwrap_or(0) & S_IFMT == S_IFDIR;
            (item.filename, is_dir)
        })
        .collect();
    entries.sort_by(|(left_name, left_dir), (right_name, right_dir)| {
        right_dir.cmp(left_dir).then_with(|| compare_names(left_name, right_name))
    });
    entries
        .into_iter()
        .map(|(name, is_dir)| json!({ "name": name, "type": if is_dir { "dir" } else { "file" } }))
        .collect()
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
    let Some(path) = dir_path.as_str().filter(|path| !path.is_empty()) else {
        return failure("Invalid path");
    };
    if !validate_remote_path(dir_path) {
        return failure(INVALID_REMOTE_PATH);
    }
    let target = match target_from_cfg(cfg) {
        Ok(target) => target,
        Err(message) => return failure(message),
    };
    let session = match connect_within(connector, &target, timeout).await {
        Ok(session) => session,
        Err(connect_failure) => return failure(connect_failure.message),
    };
    let reply = match session.mkdir(path).await {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(error.message),
    };
    connector.close(session).await;
    reply
}
