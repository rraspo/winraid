//! Wording and navigation target of each activity entry, mirroring
//! `electron/activity-format.js` and `emitActivity` in `electron/main.js`.

use serde_json::{json, Map, Value};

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
    let text = |key: &str| js_text(payload.get(key));
    let detail = |key: &str| payload.get(key).map(|value| js_text(Some(value)));
    let remote = |path: Option<&Value>, highlight: Option<&Value>| {
        let mut nav = Map::new();
        nav.insert("kind".to_string(), json!("remote"));
        if let Some(path) = path {
            nav.insert("path".to_string(), path.clone());
        }
        if let Some(highlight) = highlight {
            nav.insert("highlight".to_string(), highlight.clone());
        }
        Some(Value::Object(nav))
    };
    let reveal = |local: Option<&Value>| {
        let mut nav = Map::new();
        nav.insert("kind".to_string(), json!("reveal"));
        if let Some(local) = local {
            nav.insert("localPath".to_string(), local.clone());
        }
        Some(Value::Object(nav))
    };
    let shown = |title: String, detail: Option<String>, nav: Option<Value>| ActivityDisplay { title, detail, nav };

    match kind {
        "upload" => shown(
            format!("Uploaded {}", text("name")),
            detail("destDir"),
            remote(payload.get("destDir"), payload.get("name")),
        ),
        "move" => shown(
            format!("Moved {}", text("name")),
            Some(format!("→ {}", text("dstDir"))),
            remote(payload.get("dstDir"), payload.get("name")),
        ),
        "copy" => shown(
            format!("Copied {}", text("name")),
            Some(format!("→ {}", text("dstDir"))),
            remote(payload.get("dstDir"), payload.get("name")),
        ),
        "rename" => shown(
            format!("Renamed {} → {}", text("oldName"), text("newName")),
            None,
            remote(payload.get("dir"), payload.get("newName")),
        ),
        "delete" => shown(format!("Deleted {}", text("name")), detail("parentDir"), remote(payload.get("parentDir"), None)),
        "mkdir" => {
            let joined = json!(join_remote(payload.get("parentDir"), &text("name")));
            shown(format!("Created {}", text("name")), detail("parentDir"), remote(Some(&joined), None))
        }
        "checkout" => {
            let count = payload.get("count");
            let plural = if count.and_then(Value::as_f64) == Some(1.0) { "" } else { "s" };
            shown(
                format!("Checked out {} folder{plural}", js_text(count)),
                detail("localDir"),
                reveal(payload.get("localDir")),
            )
        }
        "download" => shown(format!("Downloaded {}", text("name")), detail("localDir"), reveal(payload.get("localDir"))),
        "verify-missing" => shown(format!("Missing on NAS: {}", text("name")), None, remote(payload.get("parentDir"), None)),
        other => shown(other.to_string(), None, None),
    }
}

/// `String(value)` as a template literal renders it: missing is
/// `undefined`, strings as they are, other values as JSON.
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Mirrors `joinRemote(base, name)`: a missing or empty base is the root,
/// and trailing slashes are trimmed before joining.
fn join_remote(base: Option<&Value>, name: &str) -> String {
    let base = match base {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        None | Some(Value::Null) | Some(Value::Bool(false)) | Some(Value::String(_)) => "/".to_string(),
        Some(other) => other.to_string(),
    };
    let trimmed = base.trim_end_matches('/');
    if trimmed.is_empty() {
        format!("/{name}")
    } else {
        format!("{trimmed}/{name}")
    }
}

/// Mirrors `failureTitle(type)`: `Upload failed`, `Move failed`,
/// `Copy failed`, `Rename failed`, `Delete failed`, `Create folder failed`
/// (mkdir), `Checkout failed`, `Download failed`; `Operation failed` for any
/// other type.
pub fn failure_title(kind: &str) -> &'static str {
    match kind {
        "upload" => "Upload failed",
        "move" => "Move failed",
        "copy" => "Copy failed",
        "rename" => "Rename failed",
        "delete" => "Delete failed",
        "mkdir" => "Create folder failed",
        "checkout" => "Checkout failed",
        "download" => "Download failed",
        _ => "Operation failed",
    }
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
    let mut entry = Map::new();
    entry.insert("type".to_string(), json!(kind));
    entry.insert("level".to_string(), json!(level));
    if let Some(connection_id) = connection_id {
        entry.insert("connectionId".to_string(), json!(connection_id));
    }
    if level == "error" {
        entry.insert("title".to_string(), json!(failure_title(kind)));
        if let Some(error) = error {
            entry.insert("detail".to_string(), json!(error));
        }
        entry.insert("nav".to_string(), Value::Null);
    } else {
        let shown = describe_activity(kind, payload);
        entry.insert("title".to_string(), json!(shown.title));
        if let Some(detail) = shown.detail {
            entry.insert("detail".to_string(), json!(detail));
        }
        entry.insert("nav".to_string(), shown.nav.unwrap_or(Value::Null));
    }
    Value::Object(entry)
}
