//! The Tauri commands behind `window.winraid.backup`. Arguments arrive as the
//! preload's positional `{ args: [...] }`; each returns the payload its
//! `electron/main.js` handler returns.
//!
//! Not ported yet: they answer `NOT_PORTED` and are not listed in
//! `commands::PORTED`, so the shell's invoke gate never reaches them until
//! the engine is wired in.

use serde_json::Value;

use crate::commands::{not_ported, CommandError};

/// `backup:run` `({ sources, localDest, connectionId })`: `{ ok: true, stats }`
/// or `{ ok: false, error }`. Progress arrives on the `backup:progress` event.
#[tauri::command]
pub async fn backup_run(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("backup_run"))
}

/// `backup:cancel`: `{ ok: true }`.
#[tauri::command]
pub async fn backup_cancel(_args: Vec<Value>) -> Result<Value, CommandError> {
    Err(not_ported("backup_cancel"))
}
