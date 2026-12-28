mod commands;
pub mod config;
pub mod desktop;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::{Emitter, Manager, WindowEvent};

pub fn run() {
    let ported: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
        commands::app_version,
        commands::window_minimize,
        commands::window_toggle_maximize,
        commands::window_close,
        commands::window_is_maximized,
        commands::config_get,
        commands::config_set,
    ];

    tauri::Builder::default()
        .invoke_handler(move |invoke| {
            // Everything the renderer can call goes through window.winraid, so
            // any app command that is not ported yet is answered here with one
            // structured error instead of an opaque "command not found".
            let command = invoke.message.command().to_string();
            if commands::PORTED.contains(&command.as_str()) || command.starts_with("plugin:") {
                ported(invoke)
            } else {
                invoke.resolver.reject(commands::not_ported(&command));
                true
            }
        })
        .setup(|app| {
            // While the port is in progress this build opens the Electron
            // build's own files in its userData folder (%APPDATA%\WinRaid on
            // Windows: the per-user config directory plus the product name, as
            // Electron resolves it) and reads and writes the same config.json
            // and Local State in place. Nothing is copied or migrated, so both
            // builds always see the same connections, saved passwords and
            // pinned host keys, and either can be launched at any time.
            //
            // WINRAID_USER_DATA points it at another folder instead, the way
            // Electron's --user-data-dir does, so a test run never touches the
            // installed app's files.
            let override_dir = std::env::var_os("WINRAID_USER_DATA").filter(|dir| !dir.is_empty());
            let store = match (override_dir, app.path().config_dir()) {
                (Some(user_data), _) => commands::ConfigStore::open(std::path::Path::new(&user_data)),
                (None, Ok(config_dir)) => commands::ConfigStore::open(&config_dir.join("WinRaid")),
                (None, Err(error)) => commands::ConfigStore::unavailable(format!(
                    "The settings folder could not be located: {error}"
                )),
            };
            app.manage(store);

            if let Some(window) = app.get_webview_window("main") {
                let maximized = Arc::new(AtomicBool::new(window.is_maximized().unwrap_or(false)));
                let watched = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::Resized(_) = event {
                        let now = watched.is_maximized().unwrap_or(false);
                        if maximized.swap(now, Ordering::SeqCst) != now {
                            let _ = watched.emit("window:maximized-changed", now);
                        }
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the WinRaid Tauri shell");
}
