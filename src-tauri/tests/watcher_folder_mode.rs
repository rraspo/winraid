//! Acceptance tests for the folder-mode decisions. Each test names the
//! JavaScript test it mirrors in `electron/folder-mode.test.js`; settings are
//! read from connection records the way `config.json` stores them.

use serde_json::{json, Value};
use winraid_lib::watcher::{deletes_local_after_upload, should_prune_empty_dirs, FolderModeSettings};

fn prunes(connection: Value) -> bool {
    should_prune_empty_dirs(&FolderModeSettings::from_connection(&connection))
}

fn deletes(connection: Value) -> bool {
    deletes_local_after_upload(&FolderModeSettings::from_connection(&connection))
}

// JS: shouldPruneEmptyDirs › prunes for mirror_clean when keepEmptyDirs is off or absent
#[test]
fn prunes_for_mirror_clean_when_keep_empty_dirs_is_off_or_absent() {
    assert!(prunes(json!({ "folderMode": "mirror_clean" })));
    assert!(prunes(json!({ "folderMode": "mirror_clean", "keepEmptyDirs": false })));
}

// JS: shouldPruneEmptyDirs › does not prune for mirror_clean when keepEmptyDirs is on
#[test]
fn does_not_prune_for_mirror_clean_when_keep_empty_dirs_is_on() {
    assert!(!prunes(json!({ "folderMode": "mirror_clean", "keepEmptyDirs": true })));
}

// JS: shouldPruneEmptyDirs › never prunes for flat or mirror, regardless of keepEmptyDirs
#[test]
fn never_prunes_for_flat_or_mirror() {
    assert!(!prunes(json!({ "folderMode": "flat" })));
    assert!(!prunes(json!({ "folderMode": "mirror" })));
    assert!(!prunes(json!({ "folderMode": "mirror", "keepEmptyDirs": true })));
}

// JS: deletesLocalAfterUpload › is true for the move operation in any folder mode
#[test]
fn deletes_for_the_move_operation_in_any_folder_mode() {
    assert!(deletes(json!({ "operation": "move", "folderMode": "flat" })));
    assert!(deletes(json!({ "operation": "move", "folderMode": "mirror" })));
}

// JS: deletesLocalAfterUpload › is true for mirror_clean even with the copy operation
#[test]
fn deletes_for_mirror_clean_even_with_the_copy_operation() {
    assert!(deletes(json!({ "operation": "copy", "folderMode": "mirror_clean" })));
}

// JS: deletesLocalAfterUpload › is false for copy connections in flat or mirror mode
#[test]
fn keeps_local_files_for_copy_connections_in_flat_or_mirror_mode() {
    assert!(!deletes(json!({ "operation": "copy", "folderMode": "flat" })));
    assert!(!deletes(json!({ "operation": "copy", "folderMode": "mirror" })));
    assert!(!deletes(json!({})));
}

#[test]
fn reads_the_settings_from_a_connection_record() {
    assert_eq!(
        FolderModeSettings::from_connection(&json!({
            "id": "c1", "folderMode": "mirror_clean", "operation": "move", "keepEmptyDirs": true
        })),
        FolderModeSettings {
            folder_mode: Some("mirror_clean".to_string()),
            operation: Some("move".to_string()),
            keep_empty_dirs: true,
        }
    );
    assert_eq!(
        FolderModeSettings::from_connection(&json!({ "folderMode": 3, "keepEmptyDirs": "yes" })),
        FolderModeSettings::default()
    );
}
