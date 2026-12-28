//! Wording and navigation target of each activity entry, mirroring
//! `electron/activity-format.js` and `emitActivity` in `electron/main.js`.

use serde_json::Value;

/// What an operation shows on the Activity screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityDisplay {
    pub title: String,
    /// Absent when the operation has no second line.
    pub detail: Option<String>,
    /// Where a click goes, as the renderer reads it
    /// (`{ kind: "remote", path, highlight? }` or
    /// `{ kind: "reveal", localPath }`); `None` when not clickable.
    pub nav: Option<Value>,
}

/// Mirrors `describeActivity(type, payload)`:
///
/// | type             | title                                  | detail             | nav |
/// |------------------|----------------------------------------|--------------------|-----|
/// | `upload`         | `Uploaded <name>`                      | `destDir`          | remote `destDir`, highlight `name` |
/// | `move`           | `Moved <name>`                         | `→ <dstDir>`       | remote `dstDir`, highlight `name` |
/// | `copy`           | `Copied <name>`                        | `→ <dstDir>`       | remote `dstDir`, highlight `name` |
/// | `rename`         | `Renamed <oldName> → <newName>`        | none               | remote `dir`, highlight `newName` |
/// | `delete`         | `Deleted <name>`                       | `parentDir`        | remote `parentDir` (no highlight) |
/// | `mkdir`          | `Created <name>`                       | `parentDir`        | remote `<parentDir>/<name>`, joined without a double slash (`/` + `New` is `/New`) |
/// | `checkout`       | `Checked out <count> folder(s)` (singular for 1) | `localDir` | reveal `localDir` |
/// | `download`       | `Downloaded <name>`                    | `localDir`         | reveal `localDir` |
/// | `verify-missing` | `Missing on NAS: <name>`               | none               | remote `parentDir` |
/// | anything else    | the type itself                        | none               | none |
pub fn describe_activity(kind: &str, payload: &Value) -> ActivityDisplay {
    let _ = (kind, payload);
    unimplemented!()
}

/// Mirrors `failureTitle(type)`: `Upload failed`, `Move failed`,
/// `Copy failed`, `Rename failed`, `Delete failed`, `Create folder failed`
/// (mkdir), `Checkout failed`, `Download failed`; `Operation failed` for any
/// other type.
pub fn failure_title(kind: &str) -> &'static str {
    let _ = kind;
    unimplemented!()
}

/// The entry `emitActivity` pushes for a user-facing operation, before the
/// store stamps `id` and `ts`:
///
/// - Failure (`level == "error"`):
///   `{ type, level, connectionId, title: failure_title(type), detail: error, nav: null }`.
/// - Otherwise: `{ type, level, connectionId, title, detail, nav }` from
///   [`describe_activity`], with `detail` left out when there is none and
///   `nav` null when there is none.
///
/// `connectionId` is left out when `connection_id` is `None` (as
/// `JSON.stringify` drops an undefined field); the failure entry leaves
/// `detail` out when `error` is `None`.
pub fn activity_entry(
    kind: &str,
    connection_id: Option<&str>,
    payload: &Value,
    level: &str,
    error: Option<&str>,
) -> Value {
    let _ = (kind, connection_id, payload, level, error);
    unimplemented!()
}
