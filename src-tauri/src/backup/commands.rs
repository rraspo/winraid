//! The Tauri commands behind `window.winraid.backup`. Arguments arrive as the
//! preload's positional `{ args: [...] }`; each returns the payload its
//! `electron/main.js` handler returns. Progress arrives on the
//! `backup:progress` event.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::browse::host_key_check;
use crate::commands::{CommandError, ConfigStore};
use crate::remote::ssh::{SshSession, SshTarget};
use crate::shell;
use crate::watcher::service::LogFn;

use super::engine::{BackupConnector, BackupEngine, ConnectFailure, ProgressSink};

/// The prefix of the message a private key that cannot be read produces.
const KEY_READ_PREFIX: &str = "Cannot read key file";

/// Opens a backup run's own SSH connection from the saved connection record,
/// enforcing the pinned host keys as every other connection does.
pub struct AppBackupConnector {
    app: AppHandle,
}

impl BackupConnector for AppBackupConnector {
    type Session = SshSession;

    async fn connect(&self, connection_id: &str) -> Result<Arc<SshSession>, ConnectFailure> {
        let record = self
            .app
            .state::<ConfigStore>()
            .connection(connection_id)
            .map_err(|error| ConnectFailure::Failed(error.message))?;
        let target = record
            .as_ref()
            .and_then(SshTarget::from_connection)
            .ok_or(ConnectFailure::NotConfigured)?;
        match SshSession::connect(&target, host_key_check(&self.app)).await {
            Ok(session) => Ok(Arc::new(session)),
            Err(message) if message.starts_with(KEY_READ_PREFIX) => Err(ConnectFailure::KeyRead(message)),
            Err(message) => Err(ConnectFailure::Failed(message)),
        }
    }
}

/// The backup engine of the app.
pub struct BackupState {
    engine: BackupEngine<AppBackupConnector>,
}

impl BackupState {
    pub fn new(app: &AppHandle) -> BackupState {
        let emitter = app.clone();
        let sink: ProgressSink = Arc::new(move |progress| {
            let _ = emitter.emit("backup:progress", progress.payload());
        });
        let log_handle = app.clone();
        let log: LogFn = Arc::new(move |level, message| shell::log(&log_handle, level, message));
        // Without a home folder no destination is inside it, so every run is
        // refused rather than allowed anywhere.
        let home = app.path().home_dir().unwrap_or_else(|_| PathBuf::new());
        let connector = Arc::new(AppBackupConnector { app: app.clone() });
        BackupState { engine: BackupEngine::new(connector, sink, home, log) }
    }
}

/// `backup:run` `({ sources, localDest, connectionId })`: `{ ok: true, stats }`
/// or `{ ok: false, error }`. Progress arrives on the `backup:progress` event.
#[tauri::command]
pub async fn backup_run(args: Vec<Value>, state: State<'_, BackupState>) -> Result<Value, CommandError> {
    let config = args.into_iter().next().unwrap_or(Value::Null);
    Ok(state.engine.run(&config).await.payload())
}

/// `backup:cancel`: `{ ok: true }`.
#[tauri::command]
pub async fn backup_cancel(state: State<'_, BackupState>) -> Result<Value, CommandError> {
    state.engine.cancel();
    Ok(json!({ "ok": true }))
}
