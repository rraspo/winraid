//! The editors' and the mirror dialogs' Tauri commands: reading and saving a
//! remote file, the folder checkout, the NAS free-space read and the
//! verify-clean / verify-delete pair. Each answers the payload its
//! `electron/main.js` handler returns, over the session the browse pool
//! already holds for the connection.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, State};

use super::checkout::remote_checkout as checkout_folders;
use super::files::{read_text_file, write_binary_file, write_text_file};
use crate::browse::{arg, connection_label, failure, is_connection_id, success_with, text, BrowseState};
use crate::commands::{CommandError, ConfigStore};
use crate::config::validate_remote_path;
use crate::desktop::activity_format::activity_entry;
use crate::desktop::logger::LogLevel;
use crate::disk_usage::remote_disk_usage as read_disk_usage;
use crate::media::frame_cache::decode_ipc_bytes;
use crate::remote::js_truthy;
use crate::remote::ssh::SshSession;
use crate::shell;
use crate::verify::{verify_clean, verify_delete};

const CONNECTION_UNAVAILABLE: &str = "Connection unavailable";

/// The pooled session of a connection, or the reply for when there is none.
async fn pooled(browse: &BrowseState, connection_id: &Value) -> Result<Arc<SshSession>, Value> {
    browse.pool.get(text(connection_id)).await.map_err(|_| failure(CONNECTION_UNAVAILABLE))
}

/// The connection's root folder (`sftp.remotePath`) without its trailing
/// slashes, empty when it has none.
fn remote_base(record: Option<&Value>) -> String {
    let root = record.and_then(|record| record.pointer("/sftp/remotePath")).and_then(Value::as_str).unwrap_or_default();
    root.trim_end_matches('/').to_string()
}

#[tauri::command]
pub async fn remote_read_file(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let path = arg(&args, 1);
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let session = match pooled(&browse, arg(&args, 0)).await {
        Ok(session) => session,
        Err(reply) => return Ok(reply),
    };
    Ok(match read_text_file(&*session, text(path)).await {
        Ok(content) => json!({ "ok": true, "content": content }),
        Err(error) => failure(error.to_string()),
    })
}

#[tauri::command]
pub async fn remote_write_file(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
) -> Result<Value, CommandError> {
    let (connection_id, path) = (arg(&args, 0), arg(&args, 1));
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let Some(content) = arg(&args, 2).as_str() else { return Ok(failure("Invalid content")) };
    let session = match pooled(&browse, connection_id).await {
        Ok(session) => session,
        Err(reply) => return Ok(reply),
    };
    let label = connection_label(&app, text(connection_id));
    Ok(match write_text_file(&*session, text(path), content).await {
        Ok(()) => {
            shell::log(&app, LogLevel::Info, &format!("Remote file written [{label}]: {}", text(path)));
            json!({ "ok": true })
        }
        Err(error) => {
            shell::log(&app, LogLevel::Error, &format!("Remote write failed [{label}]: {} - {error}", text(path)));
            failure(error.to_string())
        }
    })
}

#[tauri::command]
pub async fn remote_write_file_binary(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
) -> Result<Value, CommandError> {
    let (connection_id, path) = (arg(&args, 0), arg(&args, 1));
    if !is_connection_id(connection_id) {
        return Ok(failure("Invalid connection"));
    }
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let Some(bytes) = decode_ipc_bytes(arg(&args, 2)) else { return Ok(failure("Invalid payload")) };
    let atomic = js_truthy(arg(&args, 3).get("atomic"));
    let session = match pooled(&browse, connection_id).await {
        Ok(session) => session,
        Err(reply) => return Ok(reply),
    };
    let label = connection_label(&app, text(connection_id));
    Ok(match write_binary_file(&*session, text(path), &bytes, atomic).await {
        Ok(()) => {
            shell::log(
                &app,
                LogLevel::Info,
                &format!("Remote binary written [{label}]: {} ({} bytes)", text(path), bytes.len()),
            );
            json!({ "ok": true })
        }
        Err(error) => {
            shell::log(&app, LogLevel::Error, &format!("Remote binary write failed [{label}]: {} - {error}", text(path)));
            failure(error.to_string())
        }
    })
}

#[tauri::command]
pub async fn remote_checkout(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let (connection_id, path) = (arg(&args, 0), arg(&args, 1));
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let session = match pooled(&browse, connection_id).await {
        Ok(session) => session,
        Err(reply) => return Ok(reply),
    };
    let id = text(connection_id);
    let base = remote_base(store.connection(id)?.as_ref());
    let label = connection_label(&app, id);
    Ok(match checkout_folders(&*session, &base, text(path), Path::new(text(arg(&args, 2)))).await {
        Ok(created) => {
            let target = created.first().map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default();
            shell::log(
                &app,
                LogLevel::Info,
                &format!("Remote checkout [{label}]: {} -> {target} ({} folders)", text(path), created.len()),
            );
            let payload = json!({ "count": created.len(), "localDir": target });
            shell::record_activity(&app, activity_entry("checkout", Some(id), &payload, "info", None));
            let created: Vec<String> = created.iter().map(|folder| folder.to_string_lossy().into_owned()).collect();
            json!({ "ok": true, "created": created })
        }
        Err(error) => {
            shell::log(&app, LogLevel::Error, &format!("Remote checkout failed [{label}]: {} - {error}", text(path)));
            let message = error.to_string();
            shell::record_activity(&app, activity_entry("checkout", Some(id), &json!({}), "error", Some(&message)));
            failure(message)
        }
    })
}

#[tauri::command]
pub async fn remote_disk_usage(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let id = text(arg(&args, 0));
    let Some(record) = store.connection(id)? else { return Ok(failure("Connection not found")) };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Ok(failure("Disk usage only available for SFTP connections"));
    }
    let Ok(session) = browse.pool.get(id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    let root = record.pointer("/sftp/remotePath").and_then(Value::as_str).filter(|root| !root.is_empty()).unwrap_or("/");
    let label = connection_label(&app, id);
    Ok(match read_disk_usage(&*session, root).await {
        Ok(usage) => {
            let gigabytes = |bytes: u64| bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            shell::log(
                &app,
                LogLevel::Info,
                &format!(
                    "Remote disk usage [{label}]: {:.1} GB free of {:.1} GB",
                    gigabytes(usage.free),
                    gigabytes(usage.total)
                ),
            );
            success_with(usage)
        }
        Err(error) => {
            shell::log(&app, LogLevel::Error, &format!("Remote disk usage failed [{label}]: {error}"));
            failure(error.to_string())
        }
    })
}

#[tauri::command]
pub async fn remote_verify_clean(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let Some(folder) = arg(&args, 1).as_str() else { return Ok(failure("Cannot read local folder: invalid path")) };
    let session = match pooled(&browse, arg(&args, 0)).await {
        Ok(session) => session,
        Err(reply) => return Ok(reply),
    };
    let base = remote_base(store.connection(text(arg(&args, 0)))?.as_ref());
    Ok(match verify_clean(&*session, &base, Path::new(folder)).await {
        Ok(report) => success_with(report),
        Err(error) => failure(error),
    })
}

#[tauri::command]
pub async fn remote_verify_delete(args: Vec<Value>, app: AppHandle) -> Result<Value, CommandError> {
    let folder = text(arg(&args, 0)).to_string();
    let Some(listed) = arg(&args, 1).as_array() else { return Ok(failure("Invalid file list")) };
    let Some(rel_paths) = listed.iter().map(|path| path.as_str().map(str::to_string)).collect::<Option<Vec<String>>>()
    else {
        return Ok(failure("Invalid file list"));
    };
    let outcome = tokio::task::spawn_blocking(move || verify_delete(&folder, &rel_paths)).await;
    Ok(match outcome {
        Ok(Ok(report)) => {
            shell::log(
                &app,
                LogLevel::Info,
                &format!("Local files moved to the Recycle Bin after verification: {} moved, {} failed", report.deleted, report.errors.len()),
            );
            success_with(report)
        }
        Ok(Err(message)) => failure(message),
        Err(error) => failure(error.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::remote_base;
    use serde_json::json;

    #[test]
    fn the_base_is_the_connection_root_without_trailing_slashes() {
        let record = json!({ "sftp": { "remotePath": "/mnt/user/media//" } });
        assert_eq!(remote_base(Some(&record)), "/mnt/user/media");
    }

    #[test]
    fn a_connection_rooted_at_slash_or_without_a_root_has_an_empty_base() {
        assert_eq!(remote_base(Some(&json!({ "sftp": { "remotePath": "/" } }))), "");
        assert_eq!(remote_base(Some(&json!({ "sftp": {} }))), "");
        assert_eq!(remote_base(Some(&json!({ "sftp": { "remotePath": 5 } }))), "");
        assert_eq!(remote_base(None), "");
    }
}
