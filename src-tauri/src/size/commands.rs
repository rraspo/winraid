//! The Tauri commands behind the size-scan API of `window.winraid.remote`.
//! Arguments arrive as the preload's positional `{ args: [...] }`; each
//! command returns the payload its `electron/main.js` handler returns, and the
//! scan streams `size:level`, `size:progress`, `size:done` and `size:error`
//! events to the renderer while it runs.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use crate::browse::{Pool, PoolProvider};
use crate::commands::{CommandError, ConfigStore};
use crate::shell;
use crate::watcher::service::LogFn;

use super::cache::{save_payload, SizeCacheStore, SIZE_CACHE_FILE};
use super::scan::{outcome_payload, parse_scan_args, scan_root, SizeScanner, SizeSink};

/// What the size commands share: the scanner over the browse pool's sessions
/// and the cache file in the user-data folder.
pub struct SizeState {
    scanner: Arc<SizeScanner<PoolProvider>>,
    /// `None` when the user-data folder could not be located: nothing is
    /// loaded and a save reports failure.
    cache: Option<Arc<SizeCacheStore>>,
}

impl SizeState {
    pub fn new(app: &AppHandle, user_data: Option<&Path>, pool: Arc<Pool>) -> SizeState {
        let emitter = app.clone();
        let sink: SizeSink = Arc::new(move |event| {
            let _ = emitter.emit(event.channel(), event.payload());
        });
        let log_handle = app.clone();
        let log: LogFn = Arc::new(move |level, message| shell::log(&log_handle, level, message));
        SizeState {
            scanner: Arc::new(SizeScanner::new(Arc::new(PoolProvider::new(pool)), sink, log)),
            cache: user_data.map(|dir| Arc::new(SizeCacheStore::new(dir.join(SIZE_CACHE_FILE)))),
        }
    }
}

fn failure(message: &str) -> Value {
    json!({ "ok": false, "error": message })
}

/// The saved connection record when it is an SFTP connection; otherwise the
/// refusal the handlers return, `not_sftp` being the message for any other
/// connection type.
fn sftp_connection(store: &ConfigStore, connection_id: &str, not_sftp: &str) -> Result<Value, String> {
    let Some(record) = store.connection(connection_id).map_err(|error| error.message)? else {
        return Err("Connection not found".to_string());
    };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Err(not_sftp.to_string());
    }
    Ok(record)
}

/// A refusal, `Err(message)`, answered as `{ ok: false, error }`.
fn answered(result: Result<Value, String>) -> Result<Value, CommandError> {
    Ok(result.unwrap_or_else(|message| failure(&message)))
}

/// `remote:size-scan` `(connectionId)`: `{ ok }` / `{ ok: false, error }`.
#[tauri::command]
pub async fn remote_size_scan(
    args: Vec<Value>,
    state: State<'_, SizeState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    answered(async {
        let request = parse_scan_args(&args, false)?;
        let record = sftp_connection(&store, &request.connection_id, "Size scan only available for SFTP connections")?;
        let root = scan_root(record.pointer("/sftp/remotePath").and_then(Value::as_str));
        Ok(outcome_payload(&state.scanner.scan(&request.connection_id, &root).await))
    }
    .await)
}

/// `remote:size-cancel` `(connectionId)`: `{ ok }`.
#[tauri::command]
pub async fn remote_size_cancel(args: Vec<Value>, state: State<'_, SizeState>) -> Result<Value, CommandError> {
    match parse_scan_args(&args, false) {
        Ok(request) => {
            state.scanner.cancel(&request.connection_id);
            Ok(json!({ "ok": true }))
        }
        Err(_) => Ok(json!({ "ok": false })),
    }
}

/// `remote:size-scan-subtree` `(connectionId, subRoot)`: `{ ok }` /
/// `{ ok: false, error }`.
#[tauri::command]
pub async fn remote_size_scan_subtree(
    args: Vec<Value>,
    state: State<'_, SizeState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    answered(async {
        let request = parse_scan_args(&args, true)?;
        sftp_connection(&store, &request.connection_id, "Only SFTP supported")?;
        let sub_root = request.sub_root.unwrap_or_else(|| "/".to_string());
        Ok(outcome_payload(&state.scanner.scan_subtree(&request.connection_id, &sub_root).await))
    }
    .await)
}

/// `size:load-cache` `(connectionId)`: the saved value or `null`.
#[tauri::command]
pub async fn size_load_cache(args: Vec<Value>, state: State<'_, SizeState>) -> Result<Value, CommandError> {
    let (Some(cache), Some(connection_id)) = (state.cache.clone(), args.first().and_then(Value::as_str)) else {
        return Ok(Value::Null);
    };
    let connection_id = connection_id.to_string();
    let loaded = tauri::async_runtime::spawn_blocking(move || cache.load(&connection_id)).await.ok().flatten();
    Ok(loaded.unwrap_or(Value::Null))
}

/// `size:save-cache` `(connectionId, data)`: `{ ok }`.
#[tauri::command]
pub async fn size_save_cache(args: Vec<Value>, state: State<'_, SizeState>) -> Result<Value, CommandError> {
    let (Some(cache), Some(connection_id)) = (state.cache.clone(), args.first().and_then(Value::as_str)) else {
        return Ok(save_payload(false));
    };
    let connection_id = connection_id.to_string();
    let data = args.get(1).cloned().unwrap_or(Value::Null);
    let saved = tauri::async_runtime::spawn_blocking(move || cache.save(&connection_id, data)).await.unwrap_or(false);
    Ok(save_payload(saved))
}
