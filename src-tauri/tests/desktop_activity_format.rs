//! Acceptance tests for activity wording and navigation, mirroring
//! `electron/activity-format.test.js` case for case, plus the entry
//! `emitActivity` in `electron/main.js` builds from them.

use serde_json::{json, Value};
use winraid_lib::desktop::activity_format::{activity_entry, describe_activity, failure_title};

// ---------------------------------------------------------------------------
// activity-format.test.js: "describeActivity"
// ---------------------------------------------------------------------------

// "upload: opens the destination dir and highlights the file"
#[test]
fn upload_opens_the_destination_dir_and_highlights_the_file() {
    let shown = describe_activity("upload", &json!({ "name": "clip.mp4", "destDir": "/media/incoming" }));
    assert_eq!(shown.title, "Uploaded clip.mp4");
    assert_eq!(shown.detail.as_deref(), Some("/media/incoming"));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/incoming", "highlight": "clip.mp4" })));
}

// "move (file): opens the destination dir and highlights the file"
#[test]
fn move_file_opens_the_destination_dir_and_highlights_the_file() {
    let shown = describe_activity("move", &json!({ "name": "photo.jpg", "srcDir": "/media/a", "dstDir": "/media/archive" }));
    assert_eq!(shown.title, "Moved photo.jpg");
    assert_eq!(shown.detail.as_deref(), Some("→ /media/archive"));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/archive", "highlight": "photo.jpg" })));
}

// "move (folder): opens the destination dir and highlights the folder"
#[test]
fn move_folder_opens_the_destination_dir_and_highlights_the_folder() {
    let shown = describe_activity("move", &json!({ "name": "Trip", "srcDir": "/media/a", "dstDir": "/media/archive" }));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/archive", "highlight": "Trip" })));
}

// "copy: opens the destination dir and highlights the copy"
#[test]
fn copy_opens_the_destination_dir_and_highlights_the_copy() {
    let shown = describe_activity("copy", &json!({ "name": "photo.jpg", "dstDir": "/media/archive" }));
    assert_eq!(shown.title, "Copied photo.jpg");
    assert_eq!(shown.detail.as_deref(), Some("→ /media/archive"));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/archive", "highlight": "photo.jpg" })));
}

// "rename: opens the parent and highlights the new name"
#[test]
fn rename_opens_the_parent_and_highlights_the_new_name() {
    let shown = describe_activity("rename", &json!({ "oldName": "a.jpg", "newName": "b.jpg", "dir": "/media/a" }));
    assert_eq!(shown.title, "Renamed a.jpg → b.jpg");
    assert_eq!(shown.detail, None);
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/a", "highlight": "b.jpg" })));
}

// "delete: opens the parent with no highlight"
#[test]
fn delete_opens_the_parent_with_no_highlight() {
    let shown = describe_activity("delete", &json!({ "name": "old.mkv", "parentDir": "/media/a" }));
    assert_eq!(shown.title, "Deleted old.mkv");
    assert_eq!(shown.detail.as_deref(), Some("/media/a"));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/a" })));
}

// "mkdir: opens into the new folder"
#[test]
fn mkdir_opens_into_the_new_folder() {
    let shown = describe_activity("mkdir", &json!({ "name": "New", "parentDir": "/media" }));
    assert_eq!(shown.title, "Created New");
    assert_eq!(shown.detail.as_deref(), Some("/media"));
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/New" })));
}

// "checkout: reveals the local dir, pluralized count"
#[test]
fn checkout_reveals_the_local_dir_pluralized_count() {
    assert_eq!(describe_activity("checkout", &json!({ "count": 1, "localDir": "C:\\sync" })).title, "Checked out 1 folder");
    let shown = describe_activity("checkout", &json!({ "count": 3, "localDir": "C:\\sync" }));
    assert_eq!(shown.title, "Checked out 3 folders");
    assert_eq!(shown.detail.as_deref(), Some("C:\\sync"));
    assert_eq!(shown.nav, Some(json!({ "kind": "reveal", "localPath": "C:\\sync" })));
}

// "download: reveals the local dir"
#[test]
fn download_reveals_the_local_dir() {
    let shown = describe_activity("download", &json!({ "name": "album.zip", "localDir": "C:\\dl" }));
    assert_eq!(shown.title, "Downloaded album.zip");
    assert_eq!(shown.nav, Some(json!({ "kind": "reveal", "localPath": "C:\\dl" })));
}

// "verify-missing: opens the expected remote parent"
#[test]
fn verify_missing_opens_the_expected_remote_parent() {
    let shown = describe_activity("verify-missing", &json!({ "name": "clip.mp4", "parentDir": "/media/x" }));
    assert_eq!(shown.title, "Missing on NAS: clip.mp4");
    assert_eq!(shown.detail, None);
    assert_eq!(shown.nav, Some(json!({ "kind": "remote", "path": "/media/x" })));
}

// "joins remote root paths without a double slash"
#[test]
fn joins_remote_root_paths_without_a_double_slash() {
    let shown = describe_activity("mkdir", &json!({ "name": "New", "parentDir": "/" }));
    assert_eq!(shown.nav.unwrap()["path"], "/New");
}

#[test]
fn a_parent_with_trailing_slashes_joins_with_one_slash() {
    let shown = describe_activity("mkdir", &json!({ "name": "New", "parentDir": "/media//" }));
    assert_eq!(shown.nav.unwrap()["path"], "/media/New");
}

#[test]
fn an_unknown_type_shows_its_name_and_is_not_clickable() {
    let shown = describe_activity("defrag", &json!({ "name": "x" }));
    assert_eq!(shown.title, "defrag");
    assert_eq!(shown.detail, None);
    assert_eq!(shown.nav, None);
}

// ---------------------------------------------------------------------------
// activity-format.test.js: "failureTitle"
// ---------------------------------------------------------------------------

// "maps known types to a failure phrase"
#[test]
fn maps_known_types_to_a_failure_phrase() {
    assert_eq!(failure_title("move"), "Move failed");
    assert_eq!(failure_title("delete"), "Delete failed");
    assert_eq!(failure_title("copy"), "Copy failed");
    assert_eq!(failure_title("upload"), "Upload failed");
    assert_eq!(failure_title("rename"), "Rename failed");
    assert_eq!(failure_title("mkdir"), "Create folder failed");
    assert_eq!(failure_title("checkout"), "Checkout failed");
    assert_eq!(failure_title("download"), "Download failed");
}

// "falls back for unknown types"
#[test]
fn falls_back_for_unknown_types() {
    assert_eq!(failure_title("whatever"), "Operation failed");
    assert_eq!(failure_title("verify-missing"), "Operation failed");
}

// ---------------------------------------------------------------------------
// emitActivity
// ---------------------------------------------------------------------------

#[test]
fn a_successful_operation_becomes_a_clickable_entry() {
    let entry = activity_entry("delete", Some("c1"), &json!({ "name": "old.mkv", "parentDir": "/media/a" }), "info", None);
    assert_eq!(
        entry,
        json!({
            "type": "delete",
            "level": "info",
            "connectionId": "c1",
            "title": "Deleted old.mkv",
            "detail": "/media/a",
            "nav": { "kind": "remote", "path": "/media/a" }
        })
    );
}

#[test]
fn a_failed_operation_carries_the_error_and_is_never_clickable() {
    let entry = activity_entry(
        "move",
        Some("c1"),
        &json!({ "name": "a.jpg", "dstDir": "/media/b" }),
        "error",
        Some("Permission denied"),
    );
    assert_eq!(
        entry,
        json!({
            "type": "move",
            "level": "error",
            "connectionId": "c1",
            "title": "Move failed",
            "detail": "Permission denied",
            "nav": null
        })
    );
}

#[test]
fn absent_fields_are_left_out_rather_than_written_as_null() {
    let entry = activity_entry("rename", None, &json!({ "oldName": "a", "newName": "b", "dir": "/x" }), "info", None);
    let object = entry.as_object().unwrap();
    assert!(!object.contains_key("connectionId"));
    assert!(!object.contains_key("detail"));
    assert_eq!(entry["nav"], json!({ "kind": "remote", "path": "/x", "highlight": "b" }));

    let unknown = activity_entry("defrag", Some("c1"), &Value::Null, "info", None);
    assert!(unknown["nav"].is_null());
    assert_eq!(unknown["title"], "defrag");
}
