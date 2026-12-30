use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use tauri_plugin_autostart::ManagerExt;

use crate::browse::BrowseState;
use crate::config::{Config, ConfigError, ElectronPaths, OsCrypt};
use crate::desktop::activity::{reveal_target, tail_count};
use crate::desktop::clock::{Clock, SystemClock};
use crate::desktop::logger::{tail_file, LogLevel, TailLine};
use crate::desktop::renderer_log::format_renderer_log;
use crate::desktop::system::{fetchable_url, normalize_system_accent};
use crate::desktop::tray::{tray_command_effects, TrayCommand};
use crate::shell::{self, ActivityState, LogState, OkReply};
use crate::transfer::runtime::TransferRuntime;
use crate::remote::clipboard::{should_clear_clipboard_for_connections_change, ClipboardStore};
use crate::watcher::service::WatchService;
use crate::watcher::{
    describe_blocked_watcher, plan_launch_watchers, watchable_connections, with_watch_intent, BlockReason,
    BlockedWatcher, WatchConnection, Watchable,
};

/// Command names with a real implementation. Anything else the renderer
/// invokes is answered with `not_ported`.
pub const PORTED: &[&str] = &[
    "app_version",
    "app_get_autostart",
    "app_set_autostart",
    "window_minimize",
    "window_toggle_maximize",
    "window_close",
    "window_is_maximized",
    "config_get",
    "config_set",
    "log_get_path",
    "log_tail",
    "log_reveal",
    "log_clear",
    "log_write",
    "activity_tail",
    "activity_clear",
    "activity_reveal",
    "whatsnew_open",
    "whatsnew_close",
    "tray_open_flyout",
    "tray_show_main",
    "tray_quit",
    "tray_open_connection",
    "system_accent_color",
    "url_fetch",
    "remote_list",
    "remote_tree",
    "remote_entry_info",
    "remote_move",
    "remote_copy",
    "remote_exec_capable",
    "remote_mkdir",
    "remote_delete",
    "remote_trash_check",
    "remote_trash_list",
    "remote_trash_restore",
    "remote_trash_purge",
    "downloads_start",
    "downloads_cancel",
    "downloads_dismiss",
    "downloads_list",
    "clipboard_set",
    "clipboard_get",
    "clipboard_clear",
    "local_exists",
    "local_stat",
    "local_clear_folder",
    "ssh_forget_host_key",
    "watcher_start",
    "watcher_stop",
    "watcher_list",
    "watcher_pause_all",
    "watcher_resume_all",
    "cache_thumb_size",
    "cache_clear_thumbs",
    "cache_invalidate_file",
    "cache_video_frame_get",
    "cache_video_frame_save",
    "remote_media_scan",
    "remote_media_cancel",
    "remote_media_playability",
    "remote_video_frame_rate",
    "remote_trim_video",
    "remote_rotate_video",
    "remote_crop_video",
    "remote_edit_cancel",
    "trim_capability",
    "trim_download_ffmpeg",
    "trim_cancel_ffmpeg_download",
    "trim_locate_ffmpeg",
    "remote_size_scan",
    "remote_size_cancel",
    "remote_size_scan_subtree",
    "size_load_cache",
    "size_save_cache",
    "backup_run",
    "backup_cancel",
    "queue_list",
    "queue_stats",
    "queue_reduce_completed",
    "queue_retry",
    "queue_remove",
    "queue_clear_done",
    "queue_clear_stale",
    "queue_enqueue_batch",
    "queue_drop_upload",
    "queue_cancel",
    "queue_pause",
    "queue_resume",
    "ssh_test",
    "ssh_scan_configs",
    "ssh_list_dir",
    "ssh_mkdir",
    "remote_read_file",
    "remote_write_file",
    "remote_write_file_binary",
    "remote_checkout",
    "remote_disk_usage",
    "remote_verify_clean",
    "remote_verify_delete",
    "dialog_select_folder",
    "dialog_select_download_path",
    "local_reveal",
    "image_context_menu",
    "update_check",
    "update_install",
];

#[derive(Debug, Serialize)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

pub fn not_ported(command: &str) -> CommandError {
    CommandError {
        code: "NOT_PORTED",
        message: format!("Not available in this build yet: {command}"),
    }
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// The `enabled` argument of `app_set_autostart`: only a real boolean `true`
/// turns it on, anything else (missing, `null`, a string) turns it off.
pub fn autostart_requested(args: &[Value]) -> bool {
    matches!(args.first(), Some(Value::Bool(true)))
}

/// Whether this build is registered to start with Windows.
#[tauri::command]
pub fn app_get_autostart(app: AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|error| error.to_string())
}

/// Registers or removes the startup entry and returns the state the system
/// reports afterwards, so the renderer shows what is really in effect.
#[tauri::command]
pub fn app_set_autostart(app: AppHandle, args: Vec<Value>) -> Result<bool, String> {
    let launcher = app.autolaunch();
    if autostart_requested(&args) {
        launcher.enable()
    } else {
        launcher.disable()
    }
    .map_err(|error| error.to_string())?;
    launcher.is_enabled().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_minimize(window: WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_toggle_maximize(window: WebviewWindow) -> Result<(), String> {
    let result = if window.is_maximized().map_err(|error| error.to_string())? {
        window.unmaximize()
    } else {
        window.maximize()
    };
    result.map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_close(window: WebviewWindow) -> Result<(), String> {
    window.close().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn window_is_maximized(window: WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// The open config, shared by every command. Holds the load error instead
/// when `config.json` could not be read, so the file is never replaced by
/// defaults and every config command reports why.
pub struct ConfigStore {
    state: Mutex<Result<Config, String>>,
}

impl ConfigStore {
    /// Opens the Electron build's files under `user_data`. Neither file is
    /// written here: Local State is only ever read, and `config.json` is
    /// written only by a later `config_set`.
    pub fn open(user_data: &Path) -> ConfigStore {
        let paths = ElectronPaths::under(user_data);
        let crypto = match OsCrypt::from_local_state(&paths.local_state) {
            Ok(crypto) => Some(crypto),
            Err(error) => {
                eprintln!("[config] saved passwords cannot be decrypted or encrypted: {error}");
                None
            }
        };
        let state = Config::load(&paths.config_file, crypto).map_err(|error| error.to_string());
        match &state {
            Ok(config) => {
                for issue in config.secret_issues() {
                    eprintln!(
                        "[config] a saved {:?} of connection \"{}\" could not be read: {}",
                        issue.field, issue.connection_id, issue.error
                    );
                }
            }
            Err(reason) => eprintln!("[config] {reason}"),
        }
        ConfigStore { state: Mutex::new(state) }
    }

    /// A store that could not be opened at all.
    pub fn unavailable(reason: String) -> ConfigStore {
        ConfigStore { state: Mutex::new(Err(reason)) }
    }

    /// How the open went: the number of saved passwords that could not be
    /// read, or why `config.json` could not be loaded at all.
    pub fn load_status(&self) -> Result<usize, String> {
        self.with(|config| Ok(config.secret_issues().len())).map_err(|error| error.message)
    }

    /// The value at a dotted key, for the backend's own keys; `None` when
    /// absent or when the config could not be loaded.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.with(|config| Ok(config.get(key))).ok().flatten()
    }

    /// Saves a key the backend owns (outside the renderer allowlist).
    pub fn set_backend(&self, key: &str, value: Value) -> Result<(), String> {
        self.with(|config| {
            config
                .set(key, value)
                .map(|_| ())
                .map_err(|error| CommandError { code: "CONFIG_WRITE_FAILED", message: error.to_string() })
        })
        .map_err(|error| error.message)
    }

    pub(crate) fn with<T>(&self, action: impl FnOnce(&mut Config) -> Result<T, CommandError>) -> Result<T, CommandError> {
        let mut guard = self.state.lock().map_err(|_| CommandError {
            code: "CONFIG_UNAVAILABLE",
            message: "The settings store is unavailable after an internal error.".to_string(),
        })?;
        match guard.as_mut() {
            Ok(config) => action(config),
            Err(reason) => Err(CommandError { code: "CONFIG_UNAVAILABLE", message: reason.clone() }),
        }
    }
}

impl ConfigStore {
    /// The connection record with this id, passwords decrypted, or `None`.
    pub(crate) fn connection(&self, connection_id: &str) -> Result<Option<Value>, CommandError> {
        self.with(|config| {
            Ok(config.get("connections").and_then(|connections| {
                connections
                    .as_array()?
                    .iter()
                    .find(|record| record.get("id").and_then(Value::as_str) == Some(connection_id))
                    .cloned()
            }))
        })
    }
}

/// Before a `connections` write: a cut/copy pointer only means anything while
/// the connection it targets still resolves to the same host, user and root,
/// so an edit or a deletion that changes that empties the clipboard.
pub fn clear_clipboard_for_config_write(config: &Config, clipboard: &ClipboardStore, args: &[Value]) {
    let Some(Value::String(key)) = args.first() else { return };
    if key.split('.').next() != Some("connections") {
        return;
    }
    let old = config.get("connections").unwrap_or(Value::Null);
    let new = args.get(1).unwrap_or(&Value::Null);
    if should_clear_clipboard_for_connections_change(clipboard.get().as_ref(), &old, new) {
        clipboard.clear();
    }
}

/// `config:get` in `electron/main.js`: the whole config with no key, or the
/// value at a dotted key (`null` when absent). Saved passwords are returned
/// decrypted, as the Electron handler returns `getConfig()`, whose in-memory
/// view holds plaintext: the renderer's connection editor shows and re-sends
/// them.
pub fn config_get_reply(config: &Config, args: &[Value]) -> Result<Value, CommandError> {
    match args.first() {
        None | Some(Value::Null) => Ok(config.get_all()),
        Some(Value::String(key)) => Ok(config.get(key).unwrap_or(Value::Null)),
        Some(_) => Err(CommandError { code: "INVALID_ARGUMENT", message: "A config key must be a string.".to_string() }),
    }
}

/// `config:set` in `electron/main.js`: `{}` on success, `{ warning:
/// 'encryption-unavailable' }` when a password had to be stored in plaintext,
/// `{ error: 'forbidden key' }` for a key outside the renderer allowlist.
pub fn config_set_reply(config: &mut Config, args: Vec<Value>) -> Result<Value, CommandError> {
    let mut args = args.into_iter();
    let key = args.next();
    let value = args.next().unwrap_or(Value::Null);
    let Some(Value::String(key)) = key else {
        eprintln!("[config] refused a config write with a non-string key");
        return Ok(json!({ "error": "forbidden key" }));
    };
    match config.set_from_renderer(&key, value) {
        Ok(outcome) if outcome.encryption_warning => Ok(json!({ "warning": "encryption-unavailable" })),
        Ok(_) => Ok(json!({})),
        Err(ConfigError::ForbiddenKey(_)) => {
            eprintln!("[config] refused config write to \"{key}\": not in the allowlist");
            Ok(json!({ "error": "forbidden key" }))
        }
        Err(ConfigError::InvalidKey(_)) => {
            eprintln!("[config] refused config write to \"{key}\": malformed key");
            Ok(json!({ "error": "invalid key" }))
        }
        Err(error) => Err(CommandError { code: "CONFIG_WRITE_FAILED", message: error.to_string() }),
    }
}

#[tauri::command]
pub fn config_get(args: Vec<Value>, store: State<'_, ConfigStore>) -> Result<Value, CommandError> {
    store.with(|config| config_get_reply(config, &args))
}

#[tauri::command]
pub fn config_set(
    args: Vec<Value>,
    store: State<'_, ConfigStore>,
    browse: State<'_, BrowseState>,
) -> Result<Value, CommandError> {
    store.with(|config| {
        clear_clipboard_for_config_write(config, &browse.clipboard, &args);
        config_set_reply(config, args)
    })
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// The line count `log:tail` keeps, as `slice(-n)` with `n = 300` by
/// default: a positive number (truncated) keeps that many, a missing
/// argument 300, and anything else (0, null, not a number) every line.
pub fn log_tail_count(arg: Option<&Value>) -> usize {
    match arg {
        None => 300,
        Some(value) => match value.as_f64().map(f64::trunc) {
            Some(count) if count >= 1.0 => count as usize,
            _ => 0,
        },
    }
}

#[tauri::command]
pub fn log_get_path(logs: State<'_, LogState>) -> Option<String> {
    logs.path().map(|path| path.display().to_string())
}

#[tauri::command]
pub fn log_tail(args: Vec<Value>, logs: State<'_, LogState>) -> Vec<TailLine> {
    match logs.path() {
        Some(path) => tail_file(&path, log_tail_count(args.first()), &SystemClock.now()),
        None => Vec::new(),
    }
}

#[tauri::command]
pub fn log_reveal(app: AppHandle, logs: State<'_, LogState>) {
    if let Some(path) = logs.path() {
        if let Err(error) = tauri_plugin_opener::reveal_item_in_dir(&path) {
            shell::log(&app, LogLevel::Warn, &format!("The log file could not be shown in Explorer: {error}"));
        }
    }
}

#[tauri::command]
pub fn log_clear(logs: State<'_, LogState>) -> Result<(), CommandError> {
    logs.clear().map_err(|message| CommandError { code: "LOG_CLEAR_FAILED", message })
}

#[tauri::command]
pub fn log_write(app: AppHandle, args: Vec<Value>) {
    if let Some(formatted) = args.first().and_then(format_renderer_log) {
        shell::log(&app, formatted.level, &formatted.message);
    }
}

// ---------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn activity_tail(args: Vec<Value>, activity: State<'_, ActivityState>) -> Vec<Value> {
    let count = tail_count(args.first());
    activity.store.lock().map(|store| store.tail(count)).unwrap_or_default()
}

#[tauri::command]
pub fn activity_clear(activity: State<'_, ActivityState>) -> OkReply {
    if let Ok(mut store) = activity.store.lock() {
        store.clear();
    }
    OkReply { ok: true }
}

#[tauri::command]
pub fn activity_reveal(app: AppHandle, args: Vec<Value>) -> OkReply {
    let Some(path) = reveal_target(args.first()) else { return OkReply { ok: false } };
    match tauri_plugin_opener::reveal_item_in_dir(path) {
        Ok(()) => OkReply { ok: true },
        Err(error) => {
            shell::log(&app, LogLevel::Warn, &format!("{path} could not be shown in Explorer: {error}"));
            OkReply { ok: false }
        }
    }
}

// ---------------------------------------------------------------------------
// What's New
// ---------------------------------------------------------------------------

// Window-creating commands are async: on Windows, building a webview from a
// synchronous command deadlocks.
#[tauri::command]
pub async fn whatsnew_open(app: AppHandle) -> Result<OkReply, CommandError> {
    shell::open_whats_new(&app).map_err(|error| CommandError { code: "WINDOW_FAILED", message: error.to_string() })?;
    Ok(OkReply { ok: true })
}

#[tauri::command]
pub fn whatsnew_close(app: AppHandle) -> OkReply {
    shell::close_whats_new(&app);
    OkReply { ok: true }
}

// ---------------------------------------------------------------------------
// Tray flyout
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn tray_open_flyout(app: AppHandle) -> OkReply {
    if shell::flyout_ready(&app) {
        shell::apply_effects(&app, tray_command_effects(&TrayCommand::OpenFlyout));
    } else {
        shell::show_flyout(&app);
    }
    OkReply { ok: true }
}

#[tauri::command]
pub fn tray_show_main(app: AppHandle) -> OkReply {
    shell::apply_effects(&app, tray_command_effects(&TrayCommand::ShowMain));
    OkReply { ok: true }
}

#[tauri::command]
pub fn tray_open_connection(app: AppHandle, args: Vec<Value>) -> OkReply {
    let connection_id = args.into_iter().next().unwrap_or(Value::Null);
    shell::apply_effects(&app, tray_command_effects(&TrayCommand::OpenConnection(connection_id)));
    OkReply { ok: true }
}

#[tauri::command]
pub fn tray_quit(app: AppHandle) -> OkReply {
    shell::log(&app, LogLevel::Info, "Quit from the tray");
    shell::apply_effects(&app, tray_command_effects(&TrayCommand::Quit));
    OkReply { ok: true }
}

// ---------------------------------------------------------------------------
// System and URL
// ---------------------------------------------------------------------------

/// The Windows accent colour as Electron's `getAccentColor()` reports it:
/// DWM's colorization colour as `RRGGBBAA`.
#[cfg(windows)]
fn windows_accent_color() -> Option<String> {
    let (mut color, mut opaque) = (0u32, windows::core::BOOL::default());
    // SAFETY: both out-pointers refer to live locals.
    unsafe { windows::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut color, &mut opaque) }.ok()?;
    Some(format!("{:06x}{:02x}", color & 0x00FF_FFFF, color >> 24))
}

#[cfg(not(windows))]
fn windows_accent_color() -> Option<String> {
    None
}

#[tauri::command]
pub fn system_accent_color() -> Option<String> {
    normalize_system_accent(windows_accent_color().as_deref())
}

/// `url:fetch`: the scheme guard answers like the Electron handler; fetching
/// an allowed URL is not ported yet (nothing in the renderer calls it).
pub fn url_fetch_reply(args: &[Value]) -> Result<Value, CommandError> {
    match fetchable_url(args.first()) {
        Ok(_) => Err(not_ported("url_fetch")),
        Err(error) => Ok(json!({ "ok": false, "error": error })),
    }
}

#[tauri::command]
pub fn url_fetch(args: Vec<Value>) -> Result<Value, CommandError> {
    url_fetch_reply(&args)
}

// ---------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------

/// The raw connection records, as `getConfig().connections` (empty when the
/// config could not be loaded).
fn config_connections(store: &ConfigStore) -> Vec<Value> {
    store.get("connections").and_then(|value| value.as_array().cloned()).unwrap_or_default()
}

/// `stoppedWatchers`; `None` when absent or not a list.
fn stopped_watchers(store: &ConfigStore) -> Option<Vec<String>> {
    store.get("stoppedWatchers").and_then(|value| {
        value.as_array().map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
    })
}

fn save_stopped_watchers(app: &AppHandle, store: &ConfigStore, ids: Vec<String>) {
    if let Err(reason) = store.set_backend("stoppedWatchers", json!(ids)) {
        shell::log(app, LogLevel::Warn, &format!("The watcher start/stop choice could not be saved: {reason}"));
    }
}

/// `existsSync(folder) && statSync(folder).isDirectory()`.
fn folder_is_dir(folder: &Path) -> io::Result<bool> {
    Ok(fs::metadata(folder)?.is_dir())
}

fn watch_connections(records: &[Value]) -> Vec<WatchConnection> {
    records.iter().filter_map(WatchConnection::from_record).collect()
}

/// The connection id argument of `watcher:start` / `watcher:stop`, or the
/// Electron handlers' reply for an invalid one.
fn connection_id_arg(args: &[Value]) -> Result<String, Value> {
    match args.first().and_then(Value::as_str) {
        Some(id) if !id.trim().is_empty() => Ok(id.to_string()),
        _ => Err(json!({ "ok": false, "error": "Invalid connectionId" })),
    }
}

/// The checks `watcher:start` makes before starting, with the Electron
/// handler's reply for each failure.
pub fn watcher_start_request(connections: &[Value], args: &[Value]) -> Result<(String, PathBuf), Value> {
    let id = connection_id_arg(args)?;
    let Some(connection) = connections.iter().find(|record| record.get("id").and_then(Value::as_str) == Some(id.as_str()))
    else {
        return Err(json!({ "ok": false, "error": "connection not found" }));
    };
    let folder = match connection.get("localFolder").and_then(Value::as_str) {
        Some(folder) if !folder.is_empty() => PathBuf::from(folder),
        _ => return Err(json!({ "ok": false, "error": "no local folder configured" })),
    };
    match folder_is_dir(&folder) {
        Ok(true) => Ok((id, folder)),
        _ => Err(json!({ "ok": false, "error": "local folder does not exist or is not a directory" })),
    }
}

/// One `blocked` entry of the `watcher:resume-all` reply:
/// `{ id, name, reason }`, with `name` left out when the connection has none.
pub fn blocked_json(entry: &BlockedWatcher, connections: &[Value]) -> Value {
    let reason = match entry.reason {
        BlockReason::NoFolder => "no-folder",
        BlockReason::FolderMissing => "folder-missing",
    };
    let mut reply = serde_json::Map::new();
    reply.insert("id".to_string(), json!(entry.id));
    let name = connections
        .iter()
        .find(|record| record.get("id").and_then(Value::as_str) == Some(entry.id.as_str()))
        .and_then(|record| record.get("name"));
    if let Some(name) = name {
        reply.insert("name".to_string(), name.clone());
    }
    reply.insert("reason".to_string(), json!(reason));
    Value::Object(reply)
}

fn start_watcher(service: &WatchService, connection: &WatchConnection) {
    if let Some(folder) = &connection.local_folder {
        // A failure is logged and listed in the error state by the service.
        let _ = service.start(&connection.id, Path::new(folder));
    }
}

/// Starts the watchers at launch, as `electron/main.js` does when the app is
/// ready: every connection with a present folder that the user did not stop.
pub fn launch_watchers(app: &AppHandle) {
    let store = app.state::<ConfigStore>();
    let service = app.state::<WatchService>();
    let records = config_connections(&store);
    let stopped = stopped_watchers(&store);
    let plan = plan_launch_watchers(&watch_connections(&records), stopped.as_deref(), folder_is_dir);
    for connection in &plan.startable {
        start_watcher(&service, connection);
    }
    for entry in &plan.blocked {
        shell::log(app, LogLevel::Warn, &describe_blocked_watcher(entry));
    }
    let _ = app.emit("watcher:status", service.states_json());
}

#[tauri::command]
pub fn watcher_start(
    app: AppHandle,
    args: Vec<Value>,
    store: State<'_, ConfigStore>,
    service: State<'_, WatchService>,
) -> Value {
    let (id, folder) = match watcher_start_request(&config_connections(&store), &args) {
        Ok(request) => request,
        Err(reply) => return reply,
    };
    let _ = service.start(&id, &folder);
    save_stopped_watchers(&app, &store, with_watch_intent(stopped_watchers(&store).as_deref(), &id, true));
    // Kick the worker for any PENDING jobs that were skipped while the
    // watcher was stopped.
    if let Some(runtime) = app.try_state::<Arc<TransferRuntime>>() {
        runtime.kick_pending();
    }
    json!({ "ok": true })
}

#[tauri::command]
pub fn watcher_stop(
    app: AppHandle,
    args: Vec<Value>,
    store: State<'_, ConfigStore>,
    service: State<'_, WatchService>,
) -> Value {
    let id = match connection_id_arg(&args) {
        Ok(id) => id,
        Err(reply) => return reply,
    };
    service.stop(&id);
    save_stopped_watchers(&app, &store, with_watch_intent(stopped_watchers(&store).as_deref(), &id, false));
    json!({ "ok": true })
}

#[tauri::command]
pub fn watcher_list(service: State<'_, WatchService>) -> Value {
    service.states_json()
}

/// Stops every watcher and the transfer engine (closing its connections).
#[tauri::command]
pub fn watcher_pause_all(app: AppHandle, service: State<'_, WatchService>) -> Value {
    service.stop_all();
    if let Some(runtime) = app.try_state::<Arc<TransferRuntime>>() {
        runtime.engine.stop();
    }
    json!({ "ok": true })
}

/// Starts every connection that can be watched (not only the ones running
/// before) and clears their stopped intent; the rest come back with a reason.
#[tauri::command]
pub fn watcher_resume_all(app: AppHandle, store: State<'_, ConfigStore>, service: State<'_, WatchService>) -> Value {
    let records = config_connections(&store);
    let Watchable { startable, blocked } = watchable_connections(&watch_connections(&records), folder_is_dir);
    for connection in &startable {
        start_watcher(&service, connection);
    }
    for entry in &blocked {
        shell::log(&app, LogLevel::Warn, &describe_blocked_watcher(entry));
    }
    let started: HashSet<&str> = startable.iter().map(|connection| connection.id.as_str()).collect();
    let still_stopped =
        stopped_watchers(&store).unwrap_or_default().into_iter().filter(|id| !started.contains(id.as_str())).collect();
    save_stopped_watchers(&app, &store, still_stopped);
    if let Some(runtime) = app.try_state::<Arc<TransferRuntime>>() {
        runtime.engine.start();
    }
    let _ = app.emit("watcher:status", service.states_json());
    json!({
        "ok": true,
        "started": startable.iter().map(|connection| connection.id.clone()).collect::<Vec<_>>(),
        "blocked": blocked.iter().map(|entry| blocked_json(entry, &records)).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_file(dir: &Path, content: &str) -> std::path::PathBuf {
        let folder = dir.join("WinRaid");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.json");
        fs::write(&path, content).unwrap();
        path
    }

    fn store_with(content: &str) -> (tempfile::TempDir, std::path::PathBuf, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let path = config_file(dir.path(), content);
        let store = ConfigStore::open(dir.path());
        (dir, path, store)
    }

    const ONE_CONNECTION: &str = r#"{
        "browse": { "cacheMode": "tree" },
        "connections": [ { "id": "c1", "type": "sftp", "sftp": { "host": "nas.local", "password": "plain-secret" } } ]
    }"#;

    #[test]
    fn a_connection_is_found_by_id_with_its_password_decrypted() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let record = store.connection("c1").unwrap().unwrap();
        assert_eq!(record["sftp"]["password"], "plain-secret");
        assert!(store.connection("missing").unwrap().is_none());
    }

    fn clipboard_on_c1() -> ClipboardStore {
        let clipboard = ClipboardStore::new();
        clipboard.set(crate::remote::clipboard::ClipboardMode::Cut, "c1", &["/mnt/user/media/a".to_string()]);
        clipboard
    }

    #[test]
    fn a_connections_write_that_moves_the_host_clears_the_clipboard() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let clipboard = clipboard_on_c1();
        let args = vec![
            json!("connections"),
            json!([{ "id": "c1", "type": "sftp", "sftp": { "host": "other.local", "password": "plain-secret" } }]),
        ];
        store.with(|config| {
            clear_clipboard_for_config_write(config, &clipboard, &args);
            Ok(())
        })
        .unwrap();
        assert!(clipboard.get().is_none());
    }

    #[test]
    fn a_rename_or_another_key_keeps_the_clipboard() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let clipboard = clipboard_on_c1();
        let rename = vec![
            json!("connections"),
            json!([{ "id": "c1", "name": "Atlas", "type": "sftp", "sftp": { "host": "nas.local", "password": "x" } }]),
        ];
        let other = vec![json!("browse"), json!({ "cacheMode": "off" })];
        store.with(|config| {
            clear_clipboard_for_config_write(config, &clipboard, &rename);
            clear_clipboard_for_config_write(config, &clipboard, &other);
            Ok(())
        })
        .unwrap();
        assert!(clipboard.get().is_some());
    }

    #[test]
    fn not_ported_error_is_structured() {
        let value = serde_json::to_value(not_ported("queue_pause")).unwrap();
        assert_eq!(value["code"], "NOT_PORTED");
        assert_eq!(value["message"], "Not available in this build yet: queue_pause");
    }

    #[test]
    fn the_backend_reads_and_writes_keys_outside_the_renderer_allowlist() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        assert_eq!(store.get("whatsNewSeenVersion"), None);
        store.set_backend("whatsNewSeenVersion", json!("3.2.0")).expect("backend write");
        assert_eq!(store.get("whatsNewSeenVersion"), Some(json!("3.2.0")));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["whatsNewSeenVersion"], json!("3.2.0"));
        assert_eq!(saved["connections"][0]["id"], json!("c1"), "other keys are kept");
    }

    #[test]
    fn an_unreadable_config_refuses_backend_reads_and_writes_and_reports_why() {
        let (_dir, path, store) = store_with("{ not json");
        assert_eq!(store.get("whatsNewSeenVersion"), None);
        assert!(store.set_backend("whatsNewSeenVersion", json!("3.2.0")).is_err());
        assert!(store.load_status().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn a_loaded_config_reports_how_many_saved_passwords_could_not_be_read() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        assert_eq!(store.load_status().unwrap(), 0);
    }

    #[test]
    fn the_log_tail_count_follows_the_electron_default_of_300() {
        assert_eq!(log_tail_count(None), 300);
        assert_eq!(log_tail_count(Some(&json!(20))), 20);
        assert_eq!(log_tail_count(Some(&json!(7.9))), 7);
        assert_eq!(log_tail_count(Some(&json!(0))), 0, "slice(-0) keeps every line");
        assert_eq!(log_tail_count(Some(&json!(null))), 0, "slice(-null) keeps every line");
        assert_eq!(log_tail_count(Some(&json!("abc"))), 0, "slice(NaN) keeps every line");
    }

    #[test]
    fn the_autostart_commands_are_ported() {
        for command in ["app_get_autostart", "app_set_autostart"] {
            assert!(PORTED.contains(&command), "{command}");
        }
    }

    #[test]
    fn only_a_boolean_true_turns_autostart_on() {
        assert!(autostart_requested(&[json!(true)]));
        assert!(!autostart_requested(&[json!(false)]));
        assert!(!autostart_requested(&[json!(null)]));
        assert!(!autostart_requested(&[json!("true")]));
        assert!(!autostart_requested(&[]));
    }

    #[test]
    fn every_desktop_command_is_ported() {
        for command in [
            "log_get_path",
            "log_tail",
            "log_reveal",
            "log_clear",
            "log_write",
            "activity_tail",
            "activity_clear",
            "activity_reveal",
            "whatsnew_open",
            "whatsnew_close",
            "tray_open_flyout",
            "tray_show_main",
            "tray_quit",
            "tray_open_connection",
            "system_accent_color",
            "url_fetch",
        ] {
            assert!(PORTED.contains(&command), "{command}");
        }
    }

    #[test]
    fn url_fetch_refuses_a_non_http_url_with_the_electron_reply() {
        assert_eq!(
            url_fetch_reply(&[json!("file:///C:/Windows/win.ini")]).unwrap(),
            json!({ "ok": false, "error": "Only http(s) URLs are supported" })
        );
        assert_eq!(url_fetch_reply(&[]).unwrap(), json!({ "ok": false, "error": "Only http(s) URLs are supported" }));
        assert_eq!(url_fetch_reply(&[json!("https://example.com/a.jpg")]).unwrap_err().code, "NOT_PORTED");
    }

    #[test]
    fn config_commands_are_ported() {
        assert!(PORTED.contains(&"config_get"));
        assert!(PORTED.contains(&"config_set"));
    }

    #[test]
    fn config_get_without_a_key_returns_the_whole_view_with_plaintext_passwords() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let all = store.with(|config| config_get_reply(config, &[])).unwrap();
        assert_eq!(all["browse"]["cacheMode"], json!("tree"));
        assert_eq!(all["browse"]["cacheMutation"], json!("update"), "merged over the defaults");
        assert_eq!(all["connections"][0]["sftp"]["password"], json!("plain-secret"));

        let with_null = store.with(|config| config_get_reply(config, &[Value::Null])).unwrap();
        assert_eq!(with_null, all);
    }

    #[test]
    fn config_get_with_a_key_returns_the_value_or_null() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("browse.cacheMode")])).unwrap(), json!("tree"));
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("nothing.here")])).unwrap(), Value::Null);
    }

    #[test]
    fn config_get_refuses_a_non_string_key() {
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let error = store.with(|config| config_get_reply(config, &[json!(5)])).unwrap_err();
        assert_eq!(error.code, "INVALID_ARGUMENT");
    }

    #[test]
    fn config_set_saves_an_allowlisted_key_and_returns_an_empty_object() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let reply = store.with(|config| config_set_reply(config, vec![json!("browse.cacheMode"), json!("none")])).unwrap();
        assert_eq!(reply, json!({}));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["browse"]["cacheMode"], json!("none"));
        assert_eq!(store.with(|config| config_get_reply(config, &[json!("browse.cacheMode")])).unwrap(), json!("none"));
    }

    #[test]
    fn config_set_refuses_a_backend_key_like_the_electron_handler() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let before = fs::read_to_string(&path).unwrap();
        for args in [
            vec![json!("knownHostKeys"), json!({})],
            vec![json!("stoppedWatchers"), json!([])],
            vec![json!(42), json!(1)],
            vec![],
        ] {
            let reply = store.with(|config| config_set_reply(config, args.clone())).unwrap();
            assert_eq!(reply, json!({ "error": "forbidden key" }), "for {args:?}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn config_set_reports_a_malformed_key() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        let before = fs::read_to_string(&path).unwrap();
        let reply = store.with(|config| config_set_reply(config, vec![json!("browse..cacheMode"), json!(1)])).unwrap();
        assert_eq!(reply, json!({ "error": "invalid key" }));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn config_set_warns_when_a_new_password_is_stored_without_encryption() {
        // No Local State in the temp folder, so no key is available.
        let (_dir, _path, store) = store_with(ONE_CONNECTION);
        let mut connections = store.with(|config| config_get_reply(config, &[json!("connections")])).unwrap();
        connections[0]["sftp"]["password"] = json!("a-new-secret");
        let reply = store.with(|config| config_set_reply(config, vec![json!("connections"), connections])).unwrap();
        assert_eq!(reply, json!({ "warning": "encryption-unavailable" }));
    }

    #[test]
    fn a_config_file_that_cannot_be_read_makes_every_command_fail_and_is_left_alone() {
        let (_dir, path, store) = store_with("{ not json");
        let get = store.with(|config| config_get_reply(config, &[])).unwrap_err();
        assert_eq!(get.code, "CONFIG_UNAVAILABLE");
        let set = store.with(|config| config_set_reply(config, vec![json!("browse.cacheMode"), json!("none")])).unwrap_err();
        assert_eq!(set.code, "CONFIG_UNAVAILABLE");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn a_missing_config_file_reads_as_the_defaults_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(dir.path());
        let all = store.with(|config| config_get_reply(config, &[])).unwrap();
        assert_eq!(all, crate::config::defaults());
        assert!(!dir.path().join("WinRaid").exists());
    }

    #[test]
    fn the_watcher_commands_are_ported() {
        for command in ["watcher_start", "watcher_stop", "watcher_list", "watcher_pause_all", "watcher_resume_all"] {
            assert!(PORTED.contains(&command), "{command}");
        }
    }

    #[test]
    fn watcher_start_answers_like_the_electron_handler() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().into_owned();
        let missing = dir.path().join("gone").to_string_lossy().into_owned();
        let file = dir.path().join("a.txt");
        fs::write(&file, b"x").unwrap();
        let connections = vec![
            json!({ "id": "c1", "localFolder": folder }),
            json!({ "id": "c2" }),
            json!({ "id": "c3", "localFolder": missing }),
            json!({ "id": "c4", "localFolder": file.to_string_lossy() }),
        ];
        let invalid = json!({ "ok": false, "error": "Invalid connectionId" });
        assert_eq!(watcher_start_request(&connections, &[]).unwrap_err(), invalid);
        assert_eq!(watcher_start_request(&connections, &[json!("  ")]).unwrap_err(), invalid);
        assert_eq!(watcher_start_request(&connections, &[json!(7)]).unwrap_err(), invalid);
        assert_eq!(
            watcher_start_request(&connections, &[json!("nope")]).unwrap_err(),
            json!({ "ok": false, "error": "connection not found" })
        );
        assert_eq!(
            watcher_start_request(&connections, &[json!("c2")]).unwrap_err(),
            json!({ "ok": false, "error": "no local folder configured" })
        );
        let not_a_dir = json!({ "ok": false, "error": "local folder does not exist or is not a directory" });
        assert_eq!(watcher_start_request(&connections, &[json!("c3")]).unwrap_err(), not_a_dir);
        assert_eq!(watcher_start_request(&connections, &[json!("c4")]).unwrap_err(), not_a_dir);
        assert_eq!(watcher_start_request(&connections, &[json!("c1")]).unwrap(), ("c1".to_string(), dir.path().to_path_buf()));
    }

    #[test]
    fn a_blocked_entry_carries_the_electron_reason_and_the_name_only_when_set() {
        let records = vec![json!({ "id": "c1", "name": "Atlas" }), json!({ "id": "c2" })];
        let named = BlockedWatcher { id: "c1".to_string(), name: "Atlas".to_string(), reason: BlockReason::NoFolder };
        let unnamed = BlockedWatcher { id: "c2".to_string(), name: String::new(), reason: BlockReason::FolderMissing };
        assert_eq!(blocked_json(&named, &records), json!({ "id": "c1", "name": "Atlas", "reason": "no-folder" }));
        assert_eq!(blocked_json(&unnamed, &records), json!({ "id": "c2", "reason": "folder-missing" }));
    }

    #[test]
    fn stopped_watchers_round_trip_through_the_backend_setter() {
        let (_dir, path, store) = store_with(ONE_CONNECTION);
        assert_eq!(stopped_watchers(&store), Some(vec![]));
        store.set_backend("stoppedWatchers", json!(with_watch_intent(Some(&[]), "c1", false))).unwrap();
        assert_eq!(stopped_watchers(&store), Some(vec!["c1".to_string()]));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["stoppedWatchers"], json!(["c1"]));
    }
}
