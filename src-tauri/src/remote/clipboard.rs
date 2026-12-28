//! The app's single cut/copy clipboard: a pointer to remote paths on one
//! connection, never the files. Mirrors `electron/clipboard.js` and the
//! `clipboard:` handlers. Paste stays a renderer loop over move and copy.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `"cut"` or `"copy"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardMode {
    Cut,
    Copy,
}

/// `clipboard:get`'s `{ mode, connectionId, paths }` (null when empty).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardEntry {
    pub mode: ClipboardMode,
    pub connection_id: String,
    pub paths: Vec<String>,
}

/// One clipboard shared by every tab, as an OS clipboard is
/// (`createClipboardStore`). Safe to share across threads.
pub struct ClipboardStore {
    entry: Mutex<Option<ClipboardEntry>>,
}

impl ClipboardStore {
    /// An empty clipboard.
    pub fn new() -> ClipboardStore {
        ClipboardStore { entry: Mutex::new(None) }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Option<ClipboardEntry>> {
        self.entry.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records a fresh entry, replacing whatever was there, with its own copy
    /// of `paths`.
    pub fn set(&self, mode: ClipboardMode, connection_id: &str, paths: &[String]) {
        *self.slot() = Some(ClipboardEntry { mode, connection_id: connection_id.to_string(), paths: paths.to_vec() });
    }

    /// The current entry, or `None` when empty.
    pub fn get(&self) -> Option<ClipboardEntry> {
        self.slot().clone()
    }

    /// Empties the clipboard; a no-op when already empty.
    pub fn clear(&self) {
        *self.slot() = None;
    }
}

impl Default for ClipboardStore {
    fn default() -> ClipboardStore {
        ClipboardStore::new()
    }
}

/// Checks `clipboard:set`'s arguments as the handler does, in this order:
/// `"Invalid clipboard mode"` (not `"cut"` or `"copy"`), `"Invalid
/// connectionId"` (not a non-blank string), `"Invalid clipboard paths"` (not a
/// non-empty array of strings that all pass `validate_remote_path`).
pub fn parse_clipboard_set(mode: &Value, connection_id: &Value, paths: &Value) -> Result<ClipboardEntry, String> {
    let mode = match mode.as_str() {
        Some("cut") => ClipboardMode::Cut,
        Some("copy") => ClipboardMode::Copy,
        _ => return Err("Invalid clipboard mode".to_string()),
    };
    let connection_id = match connection_id.as_str() {
        Some(id) if !id.trim().is_empty() => id.to_string(),
        _ => return Err("Invalid connectionId".to_string()),
    };
    let invalid_paths = || "Invalid clipboard paths".to_string();
    let list = paths.as_array().filter(|list| !list.is_empty()).ok_or_else(invalid_paths)?;
    if !list.iter().all(crate::config::validate_remote_path) {
        return Err(invalid_paths());
    }
    let paths = list.iter().filter_map(Value::as_str).map(str::to_string).collect();
    Ok(ClipboardEntry { mode, connection_id, paths })
}

/// Whether a clipboard entry must be dropped because the connection it points
/// at was deleted or edited (`shouldClearClipboardForConnectionsChange`).
///
/// `old_connections` and `new_connections` are the config's `connections`
/// arrays (anything else reads as empty). False with no entry. True when no
/// connection in the new list has the entry's id. Otherwise true exactly when
/// the connection's identity changed: `type`, `sftp.host`, `sftp.port`,
/// `sftp.username` and `sftp.remotePath` compared between the old and new
/// record (a missing field differs from a present one, null included). Any
/// other field, the name included, never clears it.
pub fn should_clear_clipboard_for_connections_change(
    entry: Option<&ClipboardEntry>,
    old_connections: &Value,
    new_connections: &Value,
) -> bool {
    let Some(entry) = entry else { return false };
    let find = |list: &Value| -> Option<Value> {
        list.as_array()?
            .iter()
            .find(|connection| connection.get("id").and_then(Value::as_str) == Some(entry.connection_id.as_str()))
            .cloned()
    };
    let Some(after) = find(new_connections) else { return true };
    let before = find(old_connections);
    let identity = |record: Option<&Value>| -> [Option<Value>; 5] {
        let field = |pointer: &str| record.and_then(|value| value.pointer(pointer)).cloned();
        [field("/type"), field("/sftp/host"), field("/sftp/port"), field("/sftp/username"), field("/sftp/remotePath")]
    };
    identity(before.as_ref()) != identity(Some(&after))
}
