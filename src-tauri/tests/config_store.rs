//! Acceptance tests for the config store: defaults, loading what the Electron
//! build writes, get/set with the renderer allowlist, atomic saves and
//! untouched unknown keys. Secrets here are only exercised without a key; the
//! encrypted paths live in `config_secrets_windows.rs`.

mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};
use winraid_lib::config::{
    defaults, validate_remote_path, Config, ConfigError, ElectronPaths, SecretError, SecretField,
    CONFIG_SET_ALLOWLIST,
};

use common::*;

// ---------------------------------------------------------------------------
// Defaults and paths
// ---------------------------------------------------------------------------

#[test]
fn defaults_equal_the_electron_defaults() {
    assert_eq!(
        defaults(),
        json!({
            "backup": { "sources": [], "localDest": "" },
            "browse": { "cacheMode": "stale", "cacheMutation": "update" },
            "connections": [],
            "snapshot": { "format": "jpeg" },
            "activeConnectionId": null,
            "defaultConnection": null,
            "stoppedWatchers": []
        })
    );
}

#[test]
fn a_missing_file_loads_as_the_defaults_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("WinRaid").join("config.json");

    let config = Config::load(&path, None).expect("missing file is not an error");

    assert_eq!(config.get_all(), defaults());
    assert_eq!(config.path(), path.as_path());
    assert!(config.secret_issues().is_empty());
    assert!(!path.exists(), "loading must never create the file");
    assert!(!dir.path().join("WinRaid").exists(), "loading must never create the folder");
}

#[test]
fn electron_paths_resolve_where_the_electron_build_keeps_its_files() {
    let user_data = Path::new("C:\\Users\\someone\\AppData\\Roaming\\WinRaid");
    let paths = ElectronPaths::under(user_data);
    assert_eq!(paths.config_file, user_data.join("WinRaid").join("config.json"));
    assert_eq!(paths.local_state, user_data.join("Local State"));
}

// ---------------------------------------------------------------------------
// Loading what 3.2.0 writes
// ---------------------------------------------------------------------------

#[test]
fn loads_every_key_the_electron_build_writes() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).expect("fixture loads");

    assert_eq!(config.get("backup.localDest"), Some(json!("D:\\Backups\\Atlas")));
    assert_eq!(config.get("backup.sources"), Some(json!(["/mnt/user/media/photos", "/mnt/user/documents"])));
    assert_eq!(config.get("browse.cacheMode"), Some(json!("tree")));
    assert_eq!(config.get("browse.cacheMutation"), Some(json!("refetch")));
    assert_eq!(config.get("browse.dirsFirst"), Some(json!(true)));
    assert_eq!(config.get("snapshot.format"), Some(json!("webp")));
    assert_eq!(config.get("activeConnectionId"), Some(json!("conn-sftp-1")));
    assert_eq!(config.get("defaultConnection"), Some(json!("conn-smb-2")));
    assert_eq!(config.get("stoppedWatchers"), Some(json!(["conn-smb-2"])));
    assert_eq!(
        config.get("favoritesByConnection"),
        Some(json!({ "conn-sftp-1": ["/mnt/user/media/photos", "/mnt/user/media/videos"] }))
    );
    assert_eq!(
        config.get("knownHostKeys"),
        Some(json!({
            "nas.local:22": "SHA256:FyfjKwugwbmQ8WmytU1YW8yVG19Xc4EbZEGm0llvwvA",
            "10.0.0.1:2222": "SHA256:3A9O3fJSEoM2+I+2jzane0Q04dj9yXmSHQvGyz+21Yw"
        }))
    );
    assert_eq!(config.get("thumbSeek"), Some(json!({ "mode": "percent", "value": 10 })));
    assert_eq!(config.get("playWall.rowHeight"), Some(json!(180)));
    assert_eq!(config.get("trashByConnection.conn-sftp-1.folder"), Some(json!("/mnt/user/.trash")));
    assert_eq!(config.get("futureFeature.levels"), Some(json!([1, 2.5, "three"])));

    let connections = config.get("connections").expect("connections present");
    let connections = connections.as_array().expect("connections is an array");
    assert_eq!(connections.len(), 3);
    assert_eq!(connections[0]["sftp"]["host"], json!("nas.local"));
    assert_eq!(connections[0]["futureConnectionField"], json!({ "keep": "me" }));
    assert_eq!(connections[1]["smb"]["host"], json!("10.0.0.1"));
    assert_eq!(connections[1]["smb"]["share"], json!("archive"));
    assert_eq!(connections[2]["sftp"]["port"], json!(2222));
}

#[test]
fn a_plaintext_password_reads_back_as_is() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();
    assert_eq!(config.get("connections").unwrap()[2]["sftp"]["password"], json!("plain-fallback"));
}

#[test]
fn without_a_key_encrypted_passwords_read_empty_and_are_reported() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).expect("an unreadable secret never fails the load");

    let connections = config.get("connections").unwrap();
    assert_eq!(connections[0]["sftp"]["password"], json!(""));
    assert_eq!(connections[1]["smb"]["password"], json!(""));

    let issues = config.secret_issues();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].connection_id, "conn-sftp-1");
    assert_eq!(issues[0].field, SecretField::SftpPassword);
    assert_eq!(issues[0].error, SecretError::KeyUnavailable);
    assert_eq!(issues[1].connection_id, "conn-smb-2");
    assert_eq!(issues[1].field, SecretField::SmbPassword);
    assert_eq!(issues[1].error, SecretError::KeyUnavailable);
}

#[test]
fn saved_values_merge_over_the_defaults() {
    let (_dir, path) = config_with(r#"{ "browse": { "cacheMode": "tree" }, "extra": 1 }"#);
    let config = Config::load(&path, None).unwrap();

    assert_eq!(config.get("browse"), Some(json!({ "cacheMode": "tree", "cacheMutation": "update" })));
    assert_eq!(config.get("snapshot.format"), Some(json!("jpeg")));
    assert_eq!(config.get("backup"), Some(json!({ "sources": [], "localDest": "" })));
    assert_eq!(config.get("connections"), Some(json!([])));
    assert_eq!(config.get("stoppedWatchers"), Some(json!([])));
    assert_eq!(config.get("activeConnectionId"), Some(Value::Null));
    assert_eq!(config.get("extra"), Some(json!(1)));
}

#[test]
fn saved_arrays_and_scalars_replace_the_defaults_rather_than_merge() {
    let (_dir, path) = config_with(r#"{ "backup": { "sources": ["/a"] }, "snapshot": null }"#);
    let config = Config::load(&path, None).unwrap();

    assert_eq!(config.get("backup"), Some(json!({ "sources": ["/a"], "localDest": "" })));
    assert_eq!(config.get("snapshot"), Some(Value::Null));
}

#[test]
fn legacy_top_level_fields_move_into_the_first_connection() {
    let (_dir, path) = config_with(
        r#"{
            "localFolder": "C:\\Sync",
            "operation": "move",
            "folderMode": "dated",
            "extensions": [".jpg"],
            "watcher": { "running": true },
            "connections": [
                { "id": "c1", "type": "sftp", "sftp": { "host": "nas.local" } },
                { "id": "c2", "type": "sftp", "sftp": { "host": "10.0.0.1" } }
            ]
        }"#,
    );
    let before = fs::read_to_string(&path).unwrap();
    let config = Config::load(&path, None).unwrap();

    for legacy in ["localFolder", "operation", "folderMode", "extensions", "watcher"] {
        assert_eq!(config.get(legacy), None, "{legacy} must be gone from the top level");
    }
    let connections = config.get("connections").unwrap();
    assert_eq!(connections[0]["localFolder"], json!("C:\\Sync"));
    assert_eq!(connections[0]["operation"], json!("move"));
    assert_eq!(connections[0]["folderMode"], json!("dated"));
    assert_eq!(connections[0]["extensions"], json!([".jpg"]));
    assert!(connections[1].get("localFolder").is_none(), "only the first connection receives them");
    assert_eq!(fs::read_to_string(&path).unwrap(), before, "loading never writes");
}

#[test]
fn legacy_fields_never_overwrite_what_the_first_connection_already_has() {
    let (_dir, path) = config_with(
        r#"{
            "localFolder": "C:\\Old",
            "connections": [ { "id": "c1", "localFolder": "C:\\New", "operation": "copy" } ]
        }"#,
    );
    let config = Config::load(&path, None).unwrap();
    let connections = config.get("connections").unwrap();
    assert_eq!(connections[0]["localFolder"], json!("C:\\New"));
    assert_eq!(connections[0]["operation"], json!("copy"));
    assert_eq!(connections[0]["folderMode"], json!("flat"));
    assert_eq!(connections[0]["extensions"], json!([]));
}

#[test]
fn an_invalid_file_is_a_parse_error_and_is_left_untouched() {
    let (_dir, path) = config_with("{ \"browse\": ");
    let result = Config::load(&path, None);
    assert!(matches!(result, Err(ConfigError::Parse(_))), "got {result:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "{ \"browse\": ");
}

#[test]
fn a_non_object_file_is_a_parse_error() {
    let (_dir, path) = config_with("[1, 2, 3]");
    assert!(matches!(Config::load(&path, None), Err(ConfigError::Parse(_))));
}

// ---------------------------------------------------------------------------
// get
// ---------------------------------------------------------------------------

#[test]
fn get_follows_dotted_paths_and_returns_none_for_what_is_not_there() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();

    assert_eq!(config.get("browse.cacheMode"), Some(json!("tree")));
    assert_eq!(config.get("nothingHere"), None);
    assert_eq!(config.get("browse.nothingHere"), None);
    assert_eq!(config.get("snapshot.format.deeper"), None, "a scalar has no children");
    assert_eq!(config.get("activeConnectionId.x"), None);
}

#[test]
fn get_all_returns_the_whole_view() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();
    let all = config.get_all();
    assert_eq!(all["futureFeature"], fixture_value()["futureFeature"]);
    assert_eq!(all["knownHostKeys"], fixture_value()["knownHostKeys"]);
}

// ---------------------------------------------------------------------------
// The renderer allowlist
// ---------------------------------------------------------------------------

#[test]
fn the_allowlist_matches_the_renderer_list_entry_for_entry() {
    let source = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("src").join("platform").join("configAllowlist.js"),
    )
    .expect("src/platform/configAllowlist.js readable");
    let body = source.split('[').nth(1).and_then(|rest| rest.split(']').next()).expect("array literal");
    let electron: Vec<String> = body
        .split(',')
        .map(|item| item.trim().trim_matches('\'').trim_matches('"').to_string())
        .filter(|item| !item.is_empty())
        .collect();
    assert!(electron.len() > 10, "parsed too few entries: {electron:?}");
    assert_eq!(CONFIG_SET_ALLOWLIST.iter().map(|key| key.to_string()).collect::<Vec<_>>(), electron);
}

#[test]
fn the_renderer_may_write_an_allowlisted_key_and_it_is_saved() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    let outcome = config.set_from_renderer("browse.cacheMode", json!("none")).expect("allowed");
    assert!(!outcome.encryption_warning);
    assert_eq!(config.get("browse.cacheMode"), Some(json!("none")));
    assert_eq!(config.get("browse.cacheMutation"), Some(json!("refetch")), "siblings untouched");

    let on_disk = read_json(&path);
    assert_eq!(on_disk["browse"]["cacheMode"], json!("none"));
    assert_eq!(on_disk["browse"]["cacheMutation"], json!("refetch"));

    let reloaded = Config::load(&path, None).unwrap();
    assert_eq!(reloaded.get("browse.cacheMode"), Some(json!("none")));
}

#[test]
fn the_renderer_may_write_the_default_connection() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.set_from_renderer("defaultConnection", json!("conn-sftp-3")).unwrap();
    assert_eq!(read_json(&path)["defaultConnection"], json!("conn-sftp-3"));
}

#[test]
fn the_renderer_is_refused_keys_outside_the_allowlist_and_nothing_changes() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let before_file = fs::read_to_string(&path).unwrap();
    let before_view = config.get_all();

    for (key, top) in [
        ("knownHostKeys", "knownHostKeys"),
        ("knownHostKeys.nas.local:22", "knownHostKeys"),
        ("stoppedWatchers", "stoppedWatchers"),
        ("nonsense", "nonsense"),
        ("futureFeature.enabled", "futureFeature"),
    ] {
        let result = config.set_from_renderer(key, json!("attacker"));
        match result {
            Err(ConfigError::ForbiddenKey(refused)) => assert_eq!(refused, top, "for key {key}"),
            other => panic!("{key} must be refused as a forbidden key, got {other:?}"),
        }
    }

    assert_eq!(fs::read_to_string(&path).unwrap(), before_file, "the file must not be touched");
    assert_eq!(config.get_all(), before_view, "the view must not change");
}

#[test]
fn the_backend_may_write_the_keys_it_owns() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.set("stoppedWatchers", json!(["conn-sftp-1", "conn-smb-2"])).expect("backend-owned key");
    assert_eq!(read_json(&path)["stoppedWatchers"], json!(["conn-sftp-1", "conn-smb-2"]));
}

#[test]
fn malformed_keys_are_rejected_by_both_setters() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let before_file = fs::read_to_string(&path).unwrap();

    for key in ["", "browse..cacheMode", ".browse", "browse."] {
        assert!(
            matches!(config.set(key, json!(1)), Err(ConfigError::InvalidKey(_))),
            "set({key:?}) must be an invalid key"
        );
        assert!(
            matches!(config.set_from_renderer(key, json!(1)), Err(ConfigError::InvalidKey(_))),
            "set_from_renderer({key:?}) must be an invalid key"
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), before_file);
}

#[test]
fn a_dotted_set_creates_missing_parents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let mut config = Config::load(&path, None).unwrap();

    config.set_from_renderer("thumbSeek.mode", json!("seconds")).unwrap();
    assert_eq!(config.get("thumbSeek"), Some(json!({ "mode": "seconds" })));
    assert_eq!(read_json(&path)["thumbSeek"], json!({ "mode": "seconds" }));
}

#[test]
fn a_dotted_set_replaces_a_parent_that_is_not_an_object() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    config.set_from_renderer("activeConnectionId.nested", json!(1)).unwrap();
    assert_eq!(config.get("activeConnectionId"), Some(json!({ "nested": 1 })));
}

// ---------------------------------------------------------------------------
// Remote path validation (mirrors electron/main.validateRemotePath.test.js)
// ---------------------------------------------------------------------------

#[test]
fn remote_paths_accepted_like_the_electron_build() {
    for path in [
        "/mnt/user/data",
        "/",
        "/mnt/user/data/Documents/2024",
        "/mnt/user/..hidden",
        "/mnt/user/...dots",
        "/mnt/user/data\n",
    ] {
        assert!(validate_remote_path(&json!(path)), "{path:?} must be accepted");
    }
}

#[test]
fn remote_paths_rejected_like_the_electron_build() {
    for path in [
        json!(""),
        json!("relative/path"),
        json!("/mnt/../etc/passwd"),
        json!("/mnt/user/data/.."),
        json!("/mnt/user/../../etc"),
        json!("/valid/path\u{0}injected"),
        json!(".."),
        Value::Null,
        json!(123),
        json!(["/mnt"]),
    ] {
        assert!(!validate_remote_path(&path), "{path:?} must be rejected");
    }
}

// ---------------------------------------------------------------------------
// Saving
// ---------------------------------------------------------------------------

#[test]
fn saving_without_changes_round_trips_the_file_value_for_value() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();

    config.save().expect("save");

    let saved = read_json(&path);
    assert_eq!(saved, fixture_value(), "unknown keys, enc: strings and every value survive");

    let saved_keys: Vec<&String> = saved.as_object().unwrap().keys().collect();
    let fixture = fixture_value();
    let fixture_keys: Vec<&String> = fixture.as_object().unwrap().keys().collect();
    assert_eq!(saved_keys, fixture_keys, "top-level key order is kept");

    let saved_connection_keys: Vec<&String> = saved["connections"][0].as_object().unwrap().keys().collect();
    let fixture_connection_keys: Vec<&String> = fixture["connections"][0].as_object().unwrap().keys().collect();
    assert_eq!(saved_connection_keys, fixture_connection_keys, "nested key order is kept");
}

#[test]
fn saved_json_is_indented_with_two_spaces_like_the_electron_build() {
    let (_dir, path) = fixture_copy();
    Config::load(&path, None).unwrap().save().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let second_line = text.lines().nth(1).expect("pretty-printed");
    assert!(second_line.starts_with("  \"") && !second_line.starts_with("   "), "got {second_line:?}");
}

#[test]
fn a_change_reads_back_and_leaves_unknown_keys_untouched() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.set_from_renderer("snapshot.format", json!("png")).unwrap();

    let mut expected = fixture_value();
    expected["snapshot"]["format"] = json!("png");
    assert_eq!(read_json(&path), expected);

    let reloaded = Config::load(&path, None).unwrap();
    assert_eq!(reloaded.get("snapshot.format"), Some(json!("png")));
    assert_eq!(reloaded.get("futureFeature"), Some(fixture_value()["futureFeature"].clone()));
    assert_eq!(
        reloaded.get("connections").unwrap()[0]["futureConnectionField"],
        json!({ "keep": "me" })
    );
}

#[test]
fn saving_leaves_no_temporary_file_behind() {
    let (dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.set_from_renderer("browse.cacheMode", json!("none")).unwrap();
    config.set_from_renderer("browse.cacheMode", json!("stale")).unwrap();
    config.save().unwrap();

    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["config.json".to_string()]);
}

#[test]
fn saving_creates_the_folder_when_it_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("WinRaid").join("config.json");
    let mut config = Config::load(&path, None).unwrap();

    config.set_from_renderer("activeConnectionId", json!("c1")).unwrap();

    let saved = read_json(&path);
    assert_eq!(saved["activeConnectionId"], json!("c1"));
    assert_eq!(saved["browse"], defaults()["browse"]);
}

#[test]
fn a_save_that_cannot_write_is_an_io_error_and_the_view_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("not-a-folder");
    let path = blocker.join("config.json");
    let mut config = Config::load(&path, None).unwrap();
    // After the load, a file takes the place of the folder the save needs.
    fs::write(&blocker, "a file where the folder should be").unwrap();

    let result = config.set_from_renderer("activeConnectionId", json!("c1"));
    assert!(matches!(result, Err(ConfigError::Io(_))), "got {result:?}");
    assert_eq!(config.get("activeConnectionId"), Some(Value::Null), "a failed save rolls the view back");
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "a file where the folder should be");
}

// ---------------------------------------------------------------------------
// Secrets without a key
// ---------------------------------------------------------------------------

#[test]
fn without_a_key_a_new_password_is_stored_in_plaintext_with_a_warning() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    let mut connections = config.get("connections").unwrap();
    connections[2]["sftp"]["password"] = json!("brand-new-secret");
    let outcome = config.set_from_renderer("connections", connections).unwrap();

    assert!(outcome.encryption_warning, "the plaintext fallback must be reported");
    let on_disk = read_json(&path);
    assert_eq!(on_disk["connections"][2]["sftp"]["password"], json!("brand-new-secret"));
}

#[test]
fn without_a_key_a_write_with_no_new_secret_has_no_warning() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let outcome = config.set_from_renderer("activeConnectionId", json!("conn-sftp-3")).unwrap();
    assert!(!outcome.encryption_warning);
}

#[test]
fn without_a_key_writing_connections_back_unchanged_keeps_the_encrypted_passwords() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    // The renderer sends back exactly what it read, so the two encrypted
    // passwords arrive as "" here.
    let connections = config.get("connections").unwrap();
    let outcome = config.set_from_renderer("connections", connections).unwrap();

    assert!(!outcome.encryption_warning);
    let on_disk = read_json(&path);
    let fixture = fixture_value();
    assert_eq!(on_disk["connections"][0]["sftp"]["password"], fixture["connections"][0]["sftp"]["password"]);
    assert_eq!(on_disk["connections"][1]["smb"]["password"], fixture["connections"][1]["smb"]["password"]);
}

#[test]
fn clearing_a_password_stores_an_empty_string() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let mut connections = config.get("connections").unwrap();
    connections[2]["sftp"]["password"] = json!("");
    let outcome = config.set_from_renderer("connections", connections).unwrap();
    assert!(!outcome.encryption_warning);
    assert_eq!(read_json(&path)["connections"][2]["sftp"]["password"], json!(""));
}

#[test]
fn debug_output_never_shows_a_password() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();
    let debug = format!("{config:?}");
    assert!(!debug.contains("plain-fallback"), "Debug leaked a password: {debug}");
}
