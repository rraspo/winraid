//! The native pieces behind the renderer's folder pickers, "show in folder"
//! and the image preview's right-click menu: the real [`Pickers`],
//! [`FileManager`] and [`ImageClipboard`], and the commands that drive them.
//! What each one asks and answers is decided in [`crate::pickers`] and
//! [`crate::image_menu`]; this module only carries it out.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;

use crate::browse::{arg, BrowseState};
use crate::commands::CommandError;
use crate::desktop::logger::LogLevel;
use crate::image_menu::{
    action_for_id, download_request, image_menu_for, run_image_action, ImageClipboard, ImageMenu, ImageMenuAction,
    DOWNLOAD_REQUESTED_EVENT,
};
use crate::pickers::{local_reveal as reveal_path, select_download_path, select_folder, FileManager, Pickers};
use crate::shell::{self, MAIN_WINDOW};

/// The dialogs, parented to the main window. They block until answered, so
/// they are only used from a blocking task.
struct DialogPickers {
    app: AppHandle,
}

impl Pickers for DialogPickers {
    fn pick_folder(&self, title: Option<&str>, can_create: bool) -> Option<PathBuf> {
        let mut dialog = self.app.dialog().file().set_can_create_directories(can_create);
        if let Some(title) = title {
            dialog = dialog.set_title(title);
        }
        if let Some(window) = self.app.get_webview_window(MAIN_WINDOW) {
            dialog = dialog.set_parent(&window);
        }
        dialog.blocking_pick_folder().and_then(|chosen| chosen.into_path().ok())
    }

    fn pick_save_path(&self, default_name: Option<&str>) -> Option<PathBuf> {
        let mut dialog = self.app.dialog().file();
        if let Some(name) = default_name {
            dialog = dialog.set_file_name(name);
        }
        if let Some(window) = self.app.get_webview_window(MAIN_WINDOW) {
            dialog = dialog.set_parent(&window);
        }
        dialog.blocking_save_file().and_then(|chosen| chosen.into_path().ok())
    }
}

#[tauri::command]
pub async fn dialog_select_folder(app: AppHandle) -> Result<Value, CommandError> {
    Ok(tokio::task::spawn_blocking(move || select_folder(&DialogPickers { app })).await.unwrap_or(Value::Null))
}

#[tauri::command]
pub async fn dialog_select_download_path(args: Vec<Value>, app: AppHandle) -> Result<Value, CommandError> {
    let (default_name, is_dir) = (arg(&args, 0).clone(), arg(&args, 1).clone());
    Ok(tokio::task::spawn_blocking(move || select_download_path(&DialogPickers { app }, &default_name, &is_dir))
        .await
        .unwrap_or(Value::Null))
}

/// Explorer, with the item selected in its folder.
struct Explorer;

impl FileManager for Explorer {
    fn reveal(&self, path: &Path) -> Result<(), String> {
        tauri_plugin_opener::reveal_item_in_dir(path).map_err(|error| error.to_string())
    }
}

#[tauri::command]
pub async fn local_reveal(args: Vec<Value>) -> Result<Value, CommandError> {
    let path = arg(&args, 0).clone();
    Ok(tokio::task::spawn_blocking(move || reveal_path(&Explorer, &path)).await.unwrap_or_else(|_| json!({ "ok": false })))
}

struct SystemClipboard {
    app: AppHandle,
}

impl ImageClipboard for SystemClipboard {
    fn write_image(&self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
        self.app.clipboard().write_image(&Image::new(rgba, width, height)).map_err(|error| error.to_string())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        self.app.clipboard().write_text(text.to_string()).map_err(|error| error.to_string())
    }
}

/// The menu on screen, waiting for its pick: the item ids carry no image, so
/// the menu event is matched to the image through this.
#[derive(Default)]
pub struct ImageMenuState {
    shown: Mutex<Option<ImageMenu>>,
}

impl ImageMenuState {
    fn set(&self, menu: ImageMenu) {
        if let Ok(mut shown) = self.shown.lock() {
            *shown = Some(menu);
        }
    }

    fn take(&self) -> Option<ImageMenu> {
        self.shown.lock().ok().and_then(|mut shown| shown.take())
    }
}

/// `image:context-menu`: pops the menu up and answers at once; what a pick
/// does happens from [`on_menu_event`].
#[tauri::command]
pub async fn image_context_menu(
    args: Vec<Value>,
    app: AppHandle,
    state: State<'_, ImageMenuState>,
) -> Result<Value, CommandError> {
    if let Some(menu) = image_menu_for(arg(&args, 0), arg(&args, 1)) {
        match popup(&app, &menu) {
            Ok(()) => state.set(menu),
            Err(error) => shell::log(&app, LogLevel::Error, &format!("The image menu could not be shown: {error}")),
        }
    }
    Ok(json!({ "ok": true }))
}

fn popup(app: &AppHandle, menu: &ImageMenu) -> tauri::Result<()> {
    let items = menu
        .items
        .iter()
        .map(|item| MenuItem::with_id(app, item.id, item.label, true, None::<&str>))
        .collect::<tauri::Result<Vec<_>>>()?;
    let entries: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = items.iter().map(|item| item as _).collect();
    let native = Menu::with_items(app, &entries)?;
    let window = app.get_webview_window(MAIN_WINDOW).ok_or(tauri::Error::WindowNotFound)?;
    window.popup_menu(&native)
}

/// A pick in the image menu: the item's action runs against the pooled
/// session of the image's connection.
pub fn on_menu_event(app: &AppHandle, id: &str) {
    let Some(state) = app.try_state::<ImageMenuState>() else { return };
    let Some(menu) = state.take() else { return };
    let Some(action) = action_for_id(&menu, id) else { return };
    if action == ImageMenuAction::Download {
        // The window owns the Save dialog and the download job.
        let _ = app.emit_to(MAIN_WINDOW, DOWNLOAD_REQUESTED_EVENT, download_request(&menu));
        return;
    }
    let app = app.clone();
    // The action's future holds the clipboard and the logger across awaits
    // and is not `Send`, so it runs to completion on a thread of its own.
    std::thread::spawn(move || {
        tauri::async_runtime::block_on(async {
            let session = match app.try_state::<BrowseState>() {
                Some(browse) => browse.pool.get(&menu.connection_id).await.ok(),
                None => None,
            };
            let clipboard = SystemClipboard { app: app.clone() };
            let log = |level: &str, message: &str| {
                let level = match level {
                    "error" => LogLevel::Error,
                    "warn" => LogLevel::Warn,
                    _ => LogLevel::Info,
                };
                shell::log(&app, level, message);
            };
            run_image_action(action, &menu, session.as_deref(), &clipboard, &log).await;
        });
    });
}
