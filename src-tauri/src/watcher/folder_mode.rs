//! Folder-mode decisions, equal to `electron/folder-mode.js`.

use serde_json::Value;

/// The folder-mode settings of a connection record. Absent or non-string
/// values read as `None`; an absent or non-boolean `keepEmptyDirs` reads as
/// `false`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderModeSettings {
    /// `folderMode`: `"flat"`, `"mirror"` or `"mirror_clean"`.
    pub folder_mode: Option<String>,
    /// `operation`: `"copy"` or `"move"`.
    pub operation: Option<String>,
    /// `keepEmptyDirs`.
    pub keep_empty_dirs: bool,
}

impl FolderModeSettings {
    /// Reads the settings from a connection record as stored in `config.json`.
    pub fn from_connection(connection: &Value) -> FolderModeSettings {
        let text = |key: &str| connection.get(key).and_then(Value::as_str).map(str::to_string);
        FolderModeSettings {
            folder_mode: text("folderMode"),
            operation: text("operation"),
            keep_empty_dirs: connection.get("keepEmptyDirs").and_then(Value::as_bool).unwrap_or(false),
        }
    }
}

/// Whether a successful upload prunes empty ancestor folders on the local
/// watch tree: only `mirror_clean` prunes, and only when `keepEmptyDirs` is
/// off. Equal to `shouldPruneEmptyDirs`.
pub fn should_prune_empty_dirs(settings: &FolderModeSettings) -> bool {
    settings.folder_mode.as_deref() == Some("mirror_clean") && !settings.keep_empty_dirs
}

/// Whether the connection deletes the local file after a successful upload:
/// the `move` operation in any folder mode, or `mirror_clean`. Equal to
/// `deletesLocalAfterUpload`.
pub fn deletes_local_after_upload(settings: &FolderModeSettings) -> bool {
    settings.operation.as_deref() == Some("move") || settings.folder_mode.as_deref() == Some("mirror_clean")
}
