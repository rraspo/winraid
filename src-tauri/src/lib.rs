mod commands;
pub mod config;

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
