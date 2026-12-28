//! The Tauri commands behind the size-scan API of `window.winraid.remote`.
//! Arguments arrive as the preload's positional `{ args: [...] }`; each
//! command returns the payload its `electron/main.js` handler returns.
//!
//! Not ported yet: they answer `NOT_PORTED` and are not listed in
//! `commands::PORTED`, so the shell's invoke gate never reaches them until
//! the scanner is wired in.

use serde_json::Value;

use crate::commands::{not_ported, CommandError};

/// `remote:size-scan` `(connectionId)`: `{ ok }` / `{ ok: false, error }`.
#[tauri::command]
pub async fn remote_size_scan(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("remote_size_scan"))
}

/// `remote:size-cancel` `(connectionId)`: `{ ok }`.
#[tauri::command]
pub async fn remote_size_cancel(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("remote_size_cancel"))
}

/// `remote:size-scan-subtree` `(connectionId, subRoot)`: `{ ok }` /
/// `{ ok: false, error }`.
#[tauri::command]
pub async fn remote_size_scan_subtree(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("remote_size_scan_subtree"))
}

/// `size:load-cache` `(connectionId)`: the saved value or `null`.
#[tauri::command]
pub async fn size_load_cache(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("size_load_cache"))
}

/// `size:save-cache` `(connectionId, data)`: `{ ok }`.
#[tauri::command]
pub async fn size_save_cache(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("size_save_cache"))
}
