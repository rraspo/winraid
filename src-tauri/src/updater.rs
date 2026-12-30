//! The Tauri updater: the `update_check` and `update_install` commands of the
//! renderer's update UI and the `update:status` events it listens to, with the
//! same shapes `electron/main.js` sends.
//!
//! Updates are trusted through the minisign signature the release pipeline
//! puts on the installer: the plugin refuses an installer that does not verify
//! against the public key in `tauri.conf.json`.
//!
//! The decisions (event payloads, replies, the one-at-a-time phase machine)
//! are plain functions so they run without a window; the plugin calls sit in
//! the commands at the bottom.

use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::commands::CommandError;
use crate::desktop::logger::LogLevel;
use crate::desktop::notifications::NotifyEvent;
use crate::shell;

/// The event channel the renderer subscribes to (`update.onStatus`).
pub const STATUS_EVENT: &str = "update:status";

/// One `update:status` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Checking,
    Available { version: String },
    UpToDate { version: String },
    Downloading { percent: u8 },
    Ready { version: String },
    Error { message: String },
}

impl UpdateStatus {
    pub fn payload(&self) -> Value {
        match self {
            UpdateStatus::Checking => json!({ "status": "checking" }),
            UpdateStatus::Available { version } => json!({ "status": "available", "version": version }),
            UpdateStatus::UpToDate { version } => json!({ "status": "up-to-date", "version": version }),
            UpdateStatus::Downloading { percent } => json!({ "status": "downloading", "percent": percent }),
            UpdateStatus::Ready { version } => json!({ "status": "ready", "version": version }),
            UpdateStatus::Error { message } => json!({ "status": "error", "error": message }),
        }
    }
}

/// The reply of `update_check`: `{ ok, version }` with the latest version, or
/// `{ ok: false, error }`.
pub fn check_reply(outcome: Result<String, String>) -> Value {
    match outcome {
        Ok(version) => json!({ "ok": true, "version": version }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

/// The reply when the updater is off (a dev build has no signed release to
/// compare against).
pub fn unavailable_reply() -> Value {
    json!({ "ok": false, "error": "Not available in development mode" })
}

/// Rounded download progress, 0 to 100; 0 while the size is unknown.
pub fn download_percent(downloaded: u64, total: Option<u64>) -> u8 {
    match total {
        Some(total) if total > 0 => {
            let percent = (downloaded as f64 / total as f64 * 100.0).round();
            percent.clamp(0.0, 100.0) as u8
        }
        _ => 0,
    }
}

/// Turns the plugin's per-chunk callbacks into one event per percent.
#[derive(Debug, Default)]
pub struct PercentGate {
    last: Option<u8>,
}

impl PercentGate {
    /// The new percent when it differs from the last one reported.
    pub fn next(&mut self, downloaded: u64, total: Option<u64>) -> Option<u8> {
        let percent = download_percent(downloaded, total);
        if self.last == Some(percent) {
            return None;
        }
        self.last = Some(percent);
        Some(percent)
    }
}

/// Where the updater is: nothing running, a check or download running, or an
/// installer downloaded and waiting for `update_install`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Busy,
    Ready(String),
}

/// What a new check does given the phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    Run,
    InProgress,
    AlreadyReady(String),
}

impl Phase {
    /// Claims the phase for a check. Only `Idle` runs one.
    pub fn begin(&mut self) -> Begin {
        match self {
            Phase::Idle => {
                *self = Phase::Busy;
                Begin::Run
            }
            Phase::Busy => Begin::InProgress,
            Phase::Ready(version) => Begin::AlreadyReady(version.clone()),
        }
    }

    pub fn finish_idle(&mut self) {
        *self = Phase::Idle;
    }

    pub fn finish_ready(&mut self, version: String) {
        *self = Phase::Ready(version);
    }

    /// The version of a downloaded update, handed out once for the install.
    pub fn take_ready(&mut self) -> Option<String> {
        match std::mem::replace(self, Phase::Idle) {
            Phase::Ready(version) => Some(version),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// A downloaded installer and the update it belongs to.
struct Staged {
    update: Update,
    bytes: Vec<u8>,
}

#[derive(Default)]
pub struct UpdaterState {
    phase: Mutex<Phase>,
    staged: Mutex<Option<Staged>>,
}

impl UpdaterState {
    fn with_phase<T>(&self, action: impl FnOnce(&mut Phase) -> T) -> T {
        let mut guard = self.phase.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        action(&mut guard)
    }
}

fn emit_status<R: Runtime>(app: &AppHandle<R>, status: &UpdateStatus) {
    let _ = app.emit(STATUS_EVENT, status.payload());
}

fn fail<R: Runtime>(app: &AppHandle<R>, message: String) -> String {
    shell::log(app, LogLevel::Error, &format!("Updater: {message}"));
    emit_status(app, &UpdateStatus::Error { message: message.clone() });
    app.state::<UpdaterState>().with_phase(Phase::finish_idle);
    message
}

/// Checks for a newer signed release. When there is one it downloads it in the
/// background and announces it as ready; installing waits for `update_install`.
/// Returns the latest version (the running one when it is current).
async fn run_check<R: Runtime>(app: &AppHandle<R>) -> Result<String, String> {
    let current = app.package_info().version.to_string();
    let state = app.state::<UpdaterState>();
    match state.with_phase(Phase::begin) {
        Begin::InProgress => return Ok(current),
        Begin::AlreadyReady(version) => return Ok(version),
        Begin::Run => {}
    }

    emit_status(app, &UpdateStatus::Checking);
    shell::log(app, LogLevel::Info, "Updater: checking for updates...");
    let checked = match app.updater() {
        Ok(updater) => updater.check().await.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    let update = match checked {
        Ok(update) => update,
        Err(message) => return Err(fail(app, message)),
    };
    let Some(update) = update else {
        state.with_phase(Phase::finish_idle);
        emit_status(app, &UpdateStatus::UpToDate { version: current.clone() });
        shell::log(app, LogLevel::Info, "Updater: already up to date.");
        return Ok(current);
    };

    let version = update.version.clone();
    emit_status(app, &UpdateStatus::Available { version: version.clone() });
    shell::log(app, LogLevel::Info, &format!("Updater: update available, v{version}"));
    let background = app.clone();
    tauri::async_runtime::spawn(async move {
        download(&background, update).await;
    });
    Ok(version)
}

async fn download<R: Runtime>(app: &AppHandle<R>, update: Update) {
    let version = update.version.clone();
    let mut downloaded: u64 = 0;
    let mut gate = PercentGate::default();
    let progress_app = app.clone();
    let result = update
        .download(
            |chunk, total| {
                downloaded += chunk as u64;
                if let Some(percent) = gate.next(downloaded, total) {
                    emit_status(&progress_app, &UpdateStatus::Downloading { percent });
                }
            },
            || {},
        )
        .await;
    match result {
        Ok(bytes) => {
            let state = app.state::<UpdaterState>();
            *state.staged.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Staged { update, bytes });
            state.with_phase(|phase| phase.finish_ready(version.clone()));
            emit_status(app, &UpdateStatus::Ready { version: version.clone() });
            shell::notify_event(app, &NotifyEvent::UpdateDownloaded { version: version.clone() });
            shell::log(app, LogLevel::Info, &format!("Update downloaded: v{version}"));
        }
        Err(error) => {
            fail(app, error.to_string());
        }
    }
}

/// The check at launch. Silent when the updater is off.
pub fn check_on_launch<R: Runtime>(app: &AppHandle<R>) {
    if tauri::is_dev() {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = run_check(&handle).await;
    });
}

#[tauri::command]
pub async fn update_check(app: AppHandle) -> Value {
    if tauri::is_dev() {
        return unavailable_reply();
    }
    check_reply(run_check(&app).await)
}

/// Installs the downloaded update. The installer is started and this process
/// exits, so the call does not return on success.
#[tauri::command]
pub fn update_install(app: AppHandle) -> Result<(), CommandError> {
    let state = app.state::<UpdaterState>();
    if state.with_phase(Phase::take_ready).is_none() {
        return Err(CommandError { code: "NO_UPDATE", message: "No downloaded update to install".to_string() });
    }
    let staged = state.staged.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    let Some(Staged { update, bytes }) = staged else {
        return Err(CommandError { code: "NO_UPDATE", message: "No downloaded update to install".to_string() });
    };
    shell::flush_activity(&app);
    shell::log(&app, LogLevel::Info, &format!("Installing update v{}", update.version));
    update.install(bytes).map_err(|error| {
        let message = format!("The update could not be installed: {error}");
        shell::log(&app, LogLevel::Error, &message);
        emit_status(&app, &UpdateStatus::Error { message: message.clone() });
        CommandError { code: "INSTALL_FAILED", message }
    })
}
