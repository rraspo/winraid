//! The remote browser's Tauri commands: listing, attributes, tree, move,
//! copy, delete, mkdir, the trash, downloads, the cut/copy clipboard and the
//! local-file helpers. Each returns the payload its `electron/main.js`
//! handler returns, field for field; arguments arrive as the preload's
//! positional `{ args: [...] }`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::{CommandError, ConfigStore};
use crate::config::{validate_remote_path, HostKeyVerdict};
use crate::remote::clipboard::{parse_clipboard_set, ClipboardStore};
use crate::remote::downloads::{parse_download_request, DownloadManager, DownloadState, SessionProvider};
use crate::remote::entry_info::entry_info;
use crate::remote::listing::list_directory;
use crate::remote::local;
use crate::remote::ops::{copy_remote_path, delete_remote, make_dir, move_remote_path};
use crate::remote::pool::{BrowsePool, Connector, POOL_TTL};
use crate::remote::remote_trash::{check_trash_folder, list_trash, purge_trash, restore_from_trash};
use crate::remote::ssh::{host_key_changed_message, HostKeyCheck, SshSession, SshTarget};
use crate::remote::trash::{resolve_trash_folder, trash_context_for, TrashContext};
use crate::remote::{js_truthy, unique_id, OpContext, RemoteError};

const CONNECTION_UNAVAILABLE: &str = "Connection unavailable";
/// How often a running download publishes its progress.
const DOWNLOAD_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

/// Opens browse sessions from the saved connection records, enforcing pinned
/// host keys and pinning a new host on first use, as the Electron pool does.
pub struct AppConnector {
    app: AppHandle,
}

/// The host-key policy every SSH connection of the app follows: a pinned key
/// must match, a new host is pinned on first use.
pub fn host_key_check(app: &AppHandle) -> HostKeyCheck {
    let app = app.clone();
    Arc::new(move |host, port, raw_key| {
        let verdict = app
            .state::<ConfigStore>()
            .with(|config| {
                config.verify_host_key(host, Some(port), raw_key, true).map_err(|error| CommandError {
                    code: "CONFIG_WRITE_FAILED",
                    message: error.to_string(),
                })
            })
            .map_err(|error| error.message)?;
        match verdict {
            HostKeyVerdict::Changed { pinned, presented } => Err(host_key_changed_message(host, &pinned, &presented)),
            HostKeyVerdict::PinnedOnFirstUse { fingerprint } => {
                eprintln!("[ssh] pinned the host key of {host}:{port} on first use: {fingerprint}");
                Ok(())
            }
            HostKeyVerdict::Trusted | HostKeyVerdict::TrustedUnpinned { .. } => Ok(()),
        }
    })
}

impl Connector for AppConnector {
    type Session = SshSession;

    async fn connect(&self, connection_id: &str) -> Result<Arc<SshSession>, String> {
        let record = self.app.state::<ConfigStore>().connection(connection_id).map_err(|error| error.message)?;
        let target = record
            .as_ref()
            .and_then(SshTarget::from_connection)
            .ok_or_else(|| "not an SFTP connection".to_string())?;
        let check = host_key_check(&self.app);
        let session = SshSession::connect(&target, check).await.map_err(|error| {
            eprintln!("[pool] connecting {connection_id} failed: {error}");
            error
        })?;
        Ok(Arc::new(session))
    }

    fn is_closed(session: &SshSession) -> bool {
        session.is_closed()
    }

    async fn close(session: SshSession) {
        session.close().await;
    }
}

pub type Pool = BrowsePool<AppConnector>;

/// Downloads take their sessions from the browse pool, as `getSftp: _poolGet`.
pub struct PoolProvider {
    pool: Arc<Pool>,
}

impl PoolProvider {
    pub fn new(pool: Arc<Pool>) -> PoolProvider {
        PoolProvider { pool }
    }
}

impl SessionProvider for PoolProvider {
    type Session = SshSession;

    async fn session(&self, connection_id: &str) -> Option<Arc<SshSession>> {
        self.pool.get(connection_id).await.ok()
    }

    fn touch(&self, connection_id: &str) {
        self.pool.touch(connection_id);
    }
}

/// Everything the browse commands share.
pub struct BrowseState {
    pub pool: Arc<Pool>,
    pub clipboard: ClipboardStore,
    pub downloads: DownloadManager<PoolProvider>,
}

impl BrowseState {
    /// Must run inside the async runtime: the download manager spawns its
    /// jobs on the runtime it is created in.
    pub fn new(app: &AppHandle) -> BrowseState {
        let pool = Pool::new(AppConnector { app: app.clone() }, POOL_TTL);
        let emitter = app.clone();
        let names = app.clone();
        let downloads = DownloadManager::new(
            Arc::new(PoolProvider::new(pool.clone())),
            Arc::new(move |snapshot| {
                let _ = emitter.emit("downloads:update", snapshot);
            }),
            Arc::new(move |snapshot| {
                let connection = connection_label(&names, &snapshot.connection_id);
                match snapshot.state {
                    DownloadState::Done => eprintln!(
                        "[download] [{connection}]: {} -> {} ({} file(s))",
                        snapshot.label, snapshot.destination, snapshot.files_done
                    ),
                    DownloadState::Failed => eprintln!(
                        "[download] failed [{connection}]: {}: {}",
                        snapshot.label,
                        snapshot.error.as_deref().unwrap_or_default()
                    ),
                    _ => eprintln!(
                        "[download] canceled [{connection}]: {} after {} file(s)",
                        snapshot.label, snapshot.files_done
                    ),
                }
            }),
            DOWNLOAD_PROGRESS_INTERVAL,
        );
        BrowseState { pool, clipboard: ClipboardStore::new(), downloads }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

static NULL: Value = Value::Null;

pub(crate) fn arg(args: &[Value], index: usize) -> &Value {
    args.get(index).unwrap_or(&NULL)
}

pub(crate) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub(crate) fn failure(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

/// `{ ok: true, ...payload }`, with `ok` first as the JS object literal has it.
pub(crate) fn success_with(payload: impl Serialize) -> Value {
    let mut object = Map::new();
    object.insert("ok".to_string(), Value::Bool(true));
    if let Ok(Value::Object(fields)) = serde_json::to_value(payload) {
        object.extend(fields);
    }
    Value::Object(object)
}

pub(crate) fn connection_label(app: &AppHandle, connection_id: &str) -> String {
    app.state::<ConfigStore>()
        .connection(connection_id)
        .ok()
        .flatten()
        .and_then(|record| record.get("name").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| connection_id.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or(0)
}

fn log_warning(message: &str) {
    eprintln!("[remote] {message}");
}

pub(crate) fn is_connection_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| !id.trim().is_empty())
}

/// `_connWriteDeps`: the pooled session for a valid SFTP connection, or the
/// message the handlers return.
async fn write_session(
    store: &ConfigStore,
    browse: &BrowseState,
    connection_id: &Value,
) -> Result<(String, Arc<SshSession>), String> {
    if !is_connection_id(connection_id) {
        return Err("Invalid connectionId".to_string());
    }
    let id = text(connection_id).to_string();
    let record = store.connection(&id).map_err(|error| error.message)?;
    let Some(record) = record else { return Err("Connection not found".to_string()) };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Err("This operation is only available for SFTP connections".to_string());
    }
    let session = browse.pool.get(&id).await.map_err(|_| CONNECTION_UNAVAILABLE.to_string())?;
    Ok((id, session))
}

/// `_configuredTrashFolder`: `trashByConnection[id].folder`, blank as none.
fn configured_trash_folder(store: &ConfigStore, connection_id: &str) -> Option<String> {
    let settings = store.with(|config| Ok(config.get("trashByConnection"))).ok().flatten()?;
    resolve_trash_folder(settings.get(connection_id).and_then(|entry| entry.get("folder")))
}

/// `_trashContext`.
async fn trash_context(
    store: &ConfigStore,
    browse: &BrowseState,
    connection_id: &Value,
) -> TrashContext<Arc<SshSession>> {
    let base = write_session(store, browse, connection_id).await;
    let folder = base.as_ref().ok().and_then(|(id, _)| configured_trash_folder(store, id));
    trash_context_for(base.map(|(_, session)| session), folder)
}

fn op_context(session: &SshSession) -> OpContext<'_, SshSession> {
    OpContext { session, new_id: &unique_id, now: &now_ms, warn: &log_warning }
}

/// `Number(port) || 22`.
fn port_or_default(port: &Value) -> u16 {
    let number = match port {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    match number {
        Some(port) if port.is_finite() && port >= 1.0 && port <= f64::from(u16::MAX) && port.fract() == 0.0 => port as u16,
        _ => 22,
    }
}

// ---------------------------------------------------------------------------
// Remote browser
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn remote_list(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let path = arg(&args, 1);
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let id = text(arg(&args, 0));
    let Ok(session) = browse.pool.get(id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    Ok(match list_directory(&*session, text(path)).await {
        Ok(outcome) => {
            if let Some(capable) = outcome.exec_capable {
                browse.pool.set_exec_capable(id, capable);
            }
            json!({ "ok": true, "entries": outcome.entries })
        }
        Err(error) => failure(error.to_string()),
    })
}

#[tauri::command]
pub async fn remote_tree(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let (connection_id, root) = (arg(&args, 0), arg(&args, 1));
    if !is_connection_id(connection_id) {
        return Ok(failure("Invalid connectionId"));
    }
    if !validate_remote_path(root) {
        return Ok(failure("Invalid remote path"));
    }
    let id = text(connection_id);
    let Ok(session) = browse.pool.get(id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    Ok(match crate::remote::tree::remote_tree(&*session, text(root)).await {
        Ok(outcome) => {
            browse.pool.set_exec_capable(id, true);
            success_with(outcome)
        }
        Err(error) => {
            if matches!(error, RemoteError::Session(_)) {
                browse.pool.set_exec_capable(id, false);
            }
            failure(error.to_string())
        }
    })
}

#[tauri::command]
pub async fn remote_entry_info(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let (connection_id, path) = (arg(&args, 0), arg(&args, 1));
    if !is_connection_id(connection_id) {
        return Ok(failure("Invalid connectionId"));
    }
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let id = text(connection_id);
    let Some(record) = store.connection(id)? else { return Ok(failure("Connection not found")) };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Ok(failure("Entry attributes only available for SFTP connections"));
    }
    let Ok(session) = browse.pool.get(id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    Ok(match entry_info(&*session, text(path)).await {
        Ok(details) => success_with(details),
        Err(error) => {
            eprintln!("[entry-info] failed: {} - {error}", text(path));
            failure(error.to_string())
        }
    })
}

#[tauri::command]
pub async fn remote_move(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let (src, dst) = (arg(&args, 1), arg(&args, 2));
    if !validate_remote_path(src) || !validate_remote_path(dst) {
        return Ok(failure("Invalid remote path"));
    }
    let Ok(session) = browse.pool.get(text(arg(&args, 0))).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    let outcome = move_remote_path(&*session, text(src), text(dst), &log_warning).await;
    if outcome.ok {
        return Ok(json!({ "ok": true }));
    }
    let error = outcome.error.unwrap_or_default();
    eprintln!("[remote] move failed: {} -> {} - {error}", text(src), text(dst));
    Ok(failure(error))
}

#[tauri::command]
pub async fn remote_copy(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let (src, dst) = (arg(&args, 1), arg(&args, 2));
    if !validate_remote_path(src) || !validate_remote_path(dst) {
        return Ok(failure("Invalid remote path"));
    }
    let Ok(session) = browse.pool.get(text(arg(&args, 0))).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    let outcome = copy_remote_path(&*session, text(src), text(dst), &log_warning).await;
    if let Some(error) = &outcome.error {
        eprintln!("[remote] copy failed: {} -> {} - {error}", text(src), text(dst));
    }
    Ok(serde_json::to_value(outcome).unwrap_or(Value::Null))
}

#[tauri::command]
pub fn remote_exec_capable(args: Vec<Value>, browse: State<'_, BrowseState>) -> Value {
    json!({ "ok": true, "capable": browse.pool.exec_capable(text(arg(&args, 0))) })
}

#[tauri::command]
pub async fn remote_mkdir(args: Vec<Value>, browse: State<'_, BrowseState>) -> Result<Value, CommandError> {
    let path = arg(&args, 1);
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let Ok(session) = browse.pool.get(text(arg(&args, 0))).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    Ok(match make_dir(&*session, text(path)).await {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(error.to_string()),
    })
}

#[tauri::command]
pub async fn remote_delete(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let path = arg(&args, 1);
    if !validate_remote_path(path) {
        return Ok(failure("Invalid remote path"));
    }
    let (id, session) = match write_session(&store, &browse, arg(&args, 0)).await {
        Ok(found) => found,
        Err(error) => return Ok(failure(error)),
    };
    let folder = configured_trash_folder(&store, &id);
    let context = op_context(&session);
    Ok(match delete_remote(&context, folder.as_deref(), text(path), js_truthy(args.get(2))).await {
        Ok(outcome) => serde_json::to_value(outcome).unwrap_or(Value::Null),
        Err(error) => {
            eprintln!("[remote] delete failed: {} - {error}", text(path));
            failure(error.to_string())
        }
    })
}

// ---------------------------------------------------------------------------
// Trash
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn remote_trash_check(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let (id, session) = match write_session(&store, &browse, arg(&args, 0)).await {
        Ok(found) => found,
        Err(error) => return Ok(failure(error)),
    };
    let root = store.connection(&id)?.and_then(|record| record.pointer("/sftp/remotePath").cloned()).unwrap_or(Value::Null);
    if !validate_remote_path(&root) {
        return Ok(failure("This connection has no remote folder to check against."));
    }
    let check = check_trash_folder(&*session, &unique_id, text(&root), text(arg(&args, 1))).await;
    Ok(serde_json::to_value(check).unwrap_or(Value::Null))
}

#[tauri::command]
pub async fn remote_trash_list(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    Ok(match trash_context(&store, &browse, arg(&args, 0)).await {
        TrashContext::Error(error) => failure(error),
        TrashContext::NoFolder => json!({ "ok": true, "entries": [] }),
        TrashContext::Ready { root, deps } => match list_trash(&*deps, &root).await {
            Ok(entries) => json!({ "ok": true, "entries": entries }),
            Err(error) => {
                eprintln!("[trash] list failed: {error}");
                failure(error.to_string())
            }
        },
    })
}

const NO_TRASH_FOLDER: &str = "This connection has no trash folder configured.";

#[tauri::command]
pub async fn remote_trash_restore(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    Ok(match trash_context(&store, &browse, arg(&args, 0)).await {
        TrashContext::Error(error) => failure(error),
        TrashContext::NoFolder => failure(NO_TRASH_FOLDER),
        TrashContext::Ready { root, deps } => {
            let entry_id = text(arg(&args, 1));
            match restore_from_trash(&op_context(&deps), &root, entry_id).await {
                Ok(outcome) => success_with(outcome),
                Err(error) => {
                    eprintln!("[trash] restore failed: {entry_id} - {error}");
                    failure(error.to_string())
                }
            }
        }
    })
}

#[tauri::command]
pub async fn remote_trash_purge(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let (root, deps) = match trash_context(&store, &browse, arg(&args, 0)).await {
        TrashContext::Error(error) => return Ok(failure(error)),
        TrashContext::NoFolder => return Ok(failure(NO_TRASH_FOLDER)),
        TrashContext::Ready { root, deps } => (root, deps),
    };
    // Only a missing id empties the whole trash; anything that is not a
    // string is refused as an entry rather than read as "all".
    let entry_id = match arg(&args, 1) {
        Value::Null => None,
        Value::String(id) => Some(id.as_str()),
        _ => return Ok(failure("Invalid trash entry")),
    };
    Ok(match purge_trash(&*deps, &root, entry_id).await {
        Ok(outcome) if outcome.errors.is_empty() => json!({ "ok": true, "purged": outcome.purged }),
        Ok(outcome) => {
            for failed in &outcome.errors {
                eprintln!("[trash] purge failed: {} - {}", failed.id, failed.error);
            }
            let count = outcome.errors.len();
            json!({
                "ok": false,
                "purged": outcome.purged,
                "error": format!(
                    "{count} item{} could not be deleted: {}",
                    if count == 1 { "" } else { "s" },
                    outcome.errors[0].error
                ),
            })
        }
        Err(error) => {
            eprintln!("[trash] purge failed: {} - {error}", entry_id.unwrap_or("all entries"));
            failure(error.to_string())
        }
    })
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn downloads_start(args: Vec<Value>, browse: State<'_, BrowseState>) -> Value {
    match parse_download_request(arg(&args, 0), arg(&args, 1), arg(&args, 2)) {
        Ok((connection_id, items, destination)) => {
            let id = browse.downloads.start(&connection_id, items, &destination);
            json!({ "ok": true, "id": id })
        }
        Err(error) => failure(error),
    }
}

#[tauri::command]
pub fn downloads_cancel(args: Vec<Value>, browse: State<'_, BrowseState>) -> Value {
    json!({ "ok": browse.downloads.cancel(text(arg(&args, 0))) })
}

#[tauri::command]
pub fn downloads_dismiss(args: Vec<Value>, browse: State<'_, BrowseState>) -> Value {
    json!({ "ok": browse.downloads.dismiss(text(arg(&args, 0))) })
}

#[tauri::command]
pub fn downloads_list(browse: State<'_, BrowseState>) -> Value {
    serde_json::to_value(browse.downloads.list()).unwrap_or_else(|_| json!([]))
}

// ---------------------------------------------------------------------------
// Clipboard
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn clipboard_set(args: Vec<Value>, browse: State<'_, BrowseState>) -> Value {
    match parse_clipboard_set(arg(&args, 0), arg(&args, 1), arg(&args, 2)) {
        Ok(entry) => {
            browse.clipboard.set(entry.mode, &entry.connection_id, &entry.paths);
            json!({ "ok": true })
        }
        Err(error) => failure(error),
    }
}

#[tauri::command]
pub fn clipboard_get(browse: State<'_, BrowseState>) -> Value {
    serde_json::to_value(browse.clipboard.get()).unwrap_or(Value::Null)
}

#[tauri::command]
pub fn clipboard_clear(browse: State<'_, BrowseState>) -> Value {
    browse.clipboard.clear();
    json!({ "ok": true })
}

// ---------------------------------------------------------------------------
// Local files and host keys
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn local_exists(args: Vec<Value>) -> bool {
    local::local_exists(arg(&args, 0))
}

#[tauri::command]
pub fn local_stat(args: Vec<Value>) -> Value {
    serde_json::to_value(local::local_stat(arg(&args, 0))).unwrap_or(Value::Null)
}

#[tauri::command]
pub fn local_clear_folder(args: Vec<Value>, app: AppHandle) -> Value {
    let home = match app.path().home_dir() {
        Ok(home) => home,
        Err(error) => return failure(error.to_string()),
    };
    serde_json::to_value(local::clear_local_folder(&home, text(arg(&args, 0)))).unwrap_or(Value::Null)
}

#[tauri::command]
pub fn ssh_forget_host_key(args: Vec<Value>, store: State<'_, ConfigStore>) -> Result<Value, CommandError> {
    let host = arg(&args, 0).as_str().filter(|host| !host.trim().is_empty());
    let Some(host) = host else { return Ok(failure("Invalid host")) };
    let port = port_or_default(arg(&args, 1));
    store.with(|config| {
        config
            .forget_host_key(host, Some(port))
            .map_err(|error| CommandError { code: "CONFIG_WRITE_FAILED", message: error.to_string() })
    })?;
    eprintln!("[ssh] pinned host key forgotten for {host}:{port}; the next connect will trust the key it is offered");
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_reads_like_number_port_or_22() {
        assert_eq!(port_or_default(&json!(2222)), 2222);
        assert_eq!(port_or_default(&json!("2200")), 2200);
        assert_eq!(port_or_default(&Value::Null), 22);
        assert_eq!(port_or_default(&json!(0)), 22);
        assert_eq!(port_or_default(&json!("abc")), 22);
        assert_eq!(port_or_default(&json!(70000)), 22);
    }

    #[test]
    fn success_puts_ok_first_and_spreads_the_payload() {
        let value = success_with(json!({ "partial": false, "dirMap": {} }));
        assert_eq!(serde_json::to_string(&value).unwrap(), r#"{"ok":true,"partial":false,"dirMap":{}}"#);
    }

    #[test]
    fn a_failure_is_ok_false_with_the_message() {
        assert_eq!(failure("Invalid remote path"), json!({ "ok": false, "error": "Invalid remote path" }));
    }
}
