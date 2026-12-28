//! Local-file helpers behind the browser: the recoverable delete the sync
//! engine uses (`electron/local-delete.js`) and the `local:clear-folder`,
//! `local:exists` and `local:stat` handlers.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

/// Where a recoverable delete sends a file. The Windows Recycle Bin in
/// production; a test double in the acceptance tests.
pub trait RecycleBin {
    /// Moves `path` to the bin, or says why it could not.
    fn recycle(&self, path: &Path) -> Result<(), String>;
}

/// The Windows Recycle Bin (`shell.trashItem`).
pub struct SystemRecycleBin;

impl RecycleBin for SystemRecycleBin {
    fn recycle(&self, path: &Path) -> Result<(), String> {
        let _ = path;
        unimplemented!()
    }
}

/// `deleteLocalFile`'s `{ ok: true, recycled: true }`,
/// `{ ok: true, recycled: false, reason }` or `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalDeleteOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recycled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Deletes a file the app removes on the user's behalf, recoverably
/// (`deleteLocalFile`): the bin first (`{ ok, recycled: true }`); when the bin
/// refuses, an outright delete (`{ ok, recycled: false, reason: <bin's
/// message> }`). A file already gone counts as deleted. Any other delete
/// failure is `{ ok: false, error: <message> }`.
pub fn delete_local_file(bin: &dyn RecycleBin, path: &Path) -> LocalDeleteOutcome {
    let _ = (bin, path);
    unimplemented!()
}

/// `{ ok: true }` or `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Empties a local folder by removing and recreating it
/// (`local:clear-folder`), only strictly inside `home`. The folder is
/// resolved like `path.resolve` (relative to the current directory, `.` and
/// `..` collapsed lexically); `home` itself, anything outside it, a sibling
/// that merely starts with its name, and an empty or NUL-holding path are
/// refused with `"Path is outside the user home directory."`, touching nothing.
/// A filesystem error is `{ ok: false, error: <message> }`.
pub fn clear_local_folder(home: &Path, folder: &str) -> LocalOutcome {
    let _ = (home, folder);
    unimplemented!()
}

/// Whether a local path exists (`local:exists`). False for a non-string or
/// blank value and on any error.
pub fn local_exists(path: &Value) -> bool {
    let _ = path;
    unimplemented!()
}

/// `local:stat`'s payload: `{ ok: true, exists: false }`,
/// `{ ok: true, exists: true, size, mtime, isDirectory }` (`mtime` in
/// milliseconds) or `{ ok: false, exists: false, error }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalStat {
    pub ok: bool,
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_directory: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Stats a local path for the Properties dialog's mirror check
/// (`local:stat`). A non-string or blank value is
/// `{ ok: false, exists: false, error: "Invalid path" }`; a missing path is
/// `{ ok: true, exists: false }`, not an error.
pub fn local_stat(path: &Value) -> LocalStat {
    let _ = path;
    unimplemented!()
}
