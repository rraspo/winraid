//! The connection editor's Tauri commands: `ssh:test`, `ssh:list-dir`,
//! `ssh:mkdir` and `ssh:scan-configs`. They work on a connection that is not
//! saved yet, so each opens a connection of its own instead of using the
//! browse pool.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tauri::AppHandle;

use super::dir::{list_dir, make_dir};
use super::ssh_config::{scan_config_files, ssh_config_candidates};
use super::ssh_test::test_connection;
use super::{SetupConnector, SETUP_CONNECT_TIMEOUT};
use crate::browse::{arg, host_key_check};
use crate::commands::CommandError;
use crate::remote::ssh::{ConnectFailure, SshSession, SshTarget};

/// Opens setup connections under the app's host-key policy: a pinned key
/// must match and a new host is pinned on first use, as for a saved
/// connection.
pub struct AppSetupConnector {
    app: AppHandle,
}

impl SetupConnector for AppSetupConnector {
    type Session = SshSession;

    async fn connect(&self, target: &SshTarget) -> Result<Arc<SshSession>, ConnectFailure> {
        let session = SshSession::connect(target, host_key_check(&self.app)).await?;
        Ok(Arc::new(session))
    }

    async fn close(&self, session: Arc<SshSession>) {
        session.close().await;
    }
}

#[tauri::command]
pub async fn ssh_test(args: Vec<Value>, app: AppHandle) -> Result<Value, CommandError> {
    Ok(test_connection(&AppSetupConnector { app }, arg(&args, 0), SETUP_CONNECT_TIMEOUT).await)
}

#[tauri::command]
pub async fn ssh_list_dir(args: Vec<Value>, app: AppHandle) -> Result<Value, CommandError> {
    Ok(list_dir(&AppSetupConnector { app }, arg(&args, 0), SETUP_CONNECT_TIMEOUT).await)
}

#[tauri::command]
pub async fn ssh_mkdir(args: Vec<Value>, app: AppHandle) -> Result<Value, CommandError> {
    Ok(make_dir(&AppSetupConnector { app }, arg(&args, 0), arg(&args, 1), SETUP_CONNECT_TIMEOUT).await)
}

#[tauri::command]
pub async fn ssh_scan_configs() -> Result<Value, CommandError> {
    let found = tokio::task::spawn_blocking(|| {
        let home = home_dir();
        let username = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).ok().filter(|name| !name.is_empty());
        let candidates = ssh_config_candidates(&home, username.as_deref());
        scan_config_files(&candidates, &home)
    })
    .await
    .unwrap_or_default();
    Ok(serde_json::to_value(found).unwrap_or_else(|_| Value::Array(Vec::new())))
}

/// The user's home folder, as `os.homedir()` finds it.
fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}
