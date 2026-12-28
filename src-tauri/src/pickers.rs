//! The native pickers and "show in folder": the `dialog:selectFolder`,
//! `dialog:select-download-path` and `local:reveal` handlers of
//! `electron/main.js`. The dialogs and the file manager are behind traits so
//! the decisions run without a window.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// The folder dialog title of a download destination.
pub const DOWNLOAD_FOLDER_TITLE: &str = "Choose download destination";

/// What `dialog_select_folder` and `dialog_select_download_path` ask of the
/// OS. `None` is a cancelled dialog.
pub trait Pickers {
    /// A folder chooser. `title` is `None` for the OS default; `can_create`
    /// lets the user make a new folder in the dialog.
    fn pick_folder(&self, title: Option<&str>, can_create: bool) -> Option<PathBuf>;

    /// A save dialog proposing `default_name` (`None` for no proposal).
    fn pick_save_path(&self, default_name: Option<&str>) -> Option<PathBuf>;
}

/// `dialog:selectFolder`: a plain folder chooser (no title, no create
/// button). The reply is the chosen path as a string, or `null` when the
/// dialog was cancelled.
pub fn select_folder(pickers: &dyn Pickers) -> Value {
    let _ = pickers;
    todo!("pickers::select_folder")
}

/// `dialog:select-download-path(defaultName, isDir)`.
///
/// `is_dir` is read like JavaScript truthiness (`true`, a non-zero number or
/// a non-empty string is a folder; `false`, `0`, `""`, `null` is not).
///
/// - A folder download asks for a folder with [`DOWNLOAD_FOLDER_TITLE`] and
///   the create-folder button; `default_name` is ignored.
/// - A file download asks for a save path proposing `default_name`, which is
///   passed only when it is a non-empty string (anything else proposes
///   nothing).
///
/// The reply is the chosen path as a string, or `null` when cancelled.
pub fn select_download_path(pickers: &dyn Pickers, default_name: &Value, is_dir: &Value) -> Value {
    let _ = (pickers, default_name, is_dir);
    todo!("pickers::select_download_path")
}

/// Shows a path in the OS file manager (Explorer selects the item).
pub trait FileManager {
    /// Reveals `path`, or says why it could not.
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// `local:reveal(path)`.
///
/// - Not a string, or blank after trimming: `{ ok: false }` (no `error` key).
/// - The path is made absolute against the current folder and `.`/`..` are
///   collapsed lexically ([`crate::remote::path_guard::resolve_lexically`]);
///   one that does not exist (file or folder): `{ ok: false, error: "Local
///   path no longer exists." }`.
/// - Otherwise the manager is asked to reveal that resolved path, once:
///   `{ ok: true }`, or `{ ok: false, error }` with the manager's message when
///   it fails.
pub fn local_reveal(manager: &dyn FileManager, path: &Value) -> Value {
    let _ = (manager, path);
    todo!("pickers::local_reveal")
}
