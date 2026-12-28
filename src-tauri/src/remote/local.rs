//! Local-file helpers behind the browser: the recoverable delete the sync
//! engine uses (`electron/local-delete.js`) and the `local:clear-folder`,
//! `local:exists` and `local:stat` handlers.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use super::path_guard::{is_within_base, resolve_lexically};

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
        recycle_with_shell(path)
    }
}

#[cfg(windows)]
fn recycle_with_shell(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW};

    let absolute = resolve_lexically(path).ok_or_else(|| "The path could not be resolved".to_string())?;
    if std::fs::symlink_metadata(&absolute).is_err() {
        return Err(format!("{} does not exist", absolute.display()));
    }
    // pFrom is a list of paths, each NUL-terminated, ended by an extra NUL.
    let mut from: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    // FO_DELETE with FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI.
    let mut operation = SHFILEOPSTRUCTW {
        wFunc: 3,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: 0x0040 | 0x0010 | 0x0004 | 0x0400,
        ..Default::default()
    };
    // SAFETY: `operation` points at `from`, which outlives the call and is
    // double-NUL terminated as the API requires.
    let status = unsafe { SHFileOperationW(&mut operation) };
    if status != 0 {
        return Err(format!("The recycle bin refused the file (shell error {status:#x})"));
    }
    if operation.fAnyOperationsAborted.as_bool() {
        return Err("Moving the file to the recycle bin was canceled".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn recycle_with_shell(_path: &Path) -> Result<(), String> {
    Err("No recycle bin is available on this platform".to_string())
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
    let reason = match bin.recycle(path) {
        Ok(()) => return LocalDeleteOutcome { ok: true, recycled: Some(true), reason: None, error: None },
        Err(reason) => reason,
    };
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            LocalDeleteOutcome { ok: false, recycled: None, reason: None, error: Some(error.to_string()) }
        }
        _ => LocalDeleteOutcome { ok: true, recycled: Some(false), reason: Some(reason), error: None },
    }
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
    let outside = LocalOutcome { ok: false, error: Some("Path is outside the user home directory.".to_string()) };
    let target = Path::new(folder);
    if !is_within_base(home, target) {
        return outside;
    }
    let Some(resolved) = resolve_lexically(target) else { return outside };
    let failed = |error: std::io::Error| LocalOutcome { ok: false, error: Some(error.to_string()) };
    match std::fs::remove_dir_all(&resolved) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return failed(error),
        _ => {}
    }
    match std::fs::create_dir_all(&resolved) {
        Ok(()) => LocalOutcome { ok: true, error: None },
        Err(error) => failed(error),
    }
}

/// A non-blank string path, resolved like `path.resolve`.
fn resolved_text(path: &Value) -> Option<std::path::PathBuf> {
    let text = path.as_str().filter(|text| !text.trim().is_empty())?;
    resolve_lexically(Path::new(text))
}

/// Whether a local path exists (`local:exists`). False for a non-string or
/// blank value and on any error.
pub fn local_exists(path: &Value) -> bool {
    resolved_text(path).is_some_and(|resolved| resolved.exists())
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
    let empty = LocalStat { ok: false, exists: false, size: None, mtime: None, is_directory: None, error: None };
    if path.as_str().is_none_or(|text| text.trim().is_empty()) {
        return LocalStat { error: Some("Invalid path".to_string()), ..empty };
    }
    let Some(resolved) = resolved_text(path) else {
        return LocalStat { error: Some("The path could not be resolved".to_string()), ..empty };
    };
    let metadata = match std::fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return LocalStat { ok: true, ..empty },
        Err(error) => return LocalStat { error: Some(error.to_string()), ..empty },
    };
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0);
    LocalStat {
        ok: true,
        exists: true,
        size: Some(metadata.len()),
        mtime: Some(mtime),
        is_directory: Some(metadata.is_dir()),
        error: None,
    }
}
