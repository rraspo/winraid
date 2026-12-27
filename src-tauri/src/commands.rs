use serde::Serialize;
use tauri::{AppHandle, WebviewWindow};

/// Command names with a real implementation. Anything else the renderer
/// invokes is answered with `not_ported`.
pub const PORTED: &[&str] = &[
    "app_version",
    "window_minimize",
    "window_toggle_maximize",
    "window_close",
    "window_is_maximized",
];

#[derive(Serialize)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_ported_error_is_structured() {
        let value = serde_json::to_value(not_ported("queue_pause")).unwrap();
        assert_eq!(value["code"], "NOT_PORTED");
        assert_eq!(value["message"], "Not available in this build yet: queue_pause");
    }
}
