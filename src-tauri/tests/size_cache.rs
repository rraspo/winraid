//! Acceptance tests for `size-cache.json`, mirroring the `size:load-cache`
//! and `size:save-cache` handlers, with a cache file produced by the Electron
//! build's own code (`tests/fixtures/size-cache-3.2.0.json`: two connections,
//! a mount entry, a failed entry, nested levels, and one cache from before
//! entries carried a type).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};
use winraid_lib::size::cache::{save_payload, SizeCacheStore, SIZE_CACHE_FILE};

fn fixture_text() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("size-cache-3.2.0.json");
    fs::read_to_string(path).expect("fixture readable")
}

fn fixture_value() -> Value {
    serde_json::from_str(&fixture_text()).expect("fixture is JSON")
}

/// A temp folder holding the fixture as `size-cache.json`.
fn store_with_fixture() -> (tempfile::TempDir, PathBuf, SizeCacheStore) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(SIZE_CACHE_FILE);
    fs::write(&path, fixture_text()).expect("write fixture");
    let store = SizeCacheStore::new(path.clone());
    (dir, path, store)
}

fn empty_store() -> (tempfile::TempDir, PathBuf, SizeCacheStore) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(SIZE_CACHE_FILE);
    let store = SizeCacheStore::new(path.clone());
    (dir, path, store)
}

fn file_value(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("cache readable")).expect("cache is JSON")
}

#[test]
fn the_cache_file_is_named_as_the_electron_build_names_it() {
    assert_eq!(SIZE_CACHE_FILE, "size-cache.json");
}

// ---- load ----

#[test]
fn a_cache_written_by_the_electron_build_loads_unchanged() {
    let (_dir, _path, store) = store_with_fixture();
    let expected = fixture_value();
    assert_eq!(store.load("conn-1111").as_ref(), Some(&expected["conn-1111"]));
    assert_eq!(store.load("conn-2222").as_ref(), Some(&expected["conn-2222"]));
}

#[test]
fn the_loaded_tree_keeps_the_mount_and_failed_statuses() {
    let (_dir, _path, store) = store_with_fixture();
    let cached = store.load("conn-1111").expect("cached");
    let children = cached["tree"]["children"].as_array().expect("children");
    let status_of = |name: &str| {
        children.iter().find(|node| node["name"] == name).and_then(|node| node["status"].as_str()).map(str::to_string)
    };
    assert_eq!(status_of("Archive").as_deref(), Some("mount"));
    assert_eq!(status_of("Private").as_deref(), Some("failed"));
    assert_eq!(status_of("Photos"), None);
    assert_eq!(cached["scanMeta"]["totalFolders"], json!(5));
}

#[test]
fn an_entry_from_before_nodes_carried_a_type_still_loads() {
    let (_dir, _path, store) = store_with_fixture();
    let cached = store.load("conn-2222").expect("cached");
    assert!(cached["tree"]["children"][0].get("type").is_none());
    assert_eq!(cached["tree"]["children"][0]["sizeKb"], json!(300));
}

#[test]
fn an_unknown_connection_loads_nothing() {
    let (_dir, _path, store) = store_with_fixture();
    assert_eq!(store.load("conn-9999"), None);
}

#[test]
fn a_blank_connection_id_loads_nothing() {
    let (_dir, _path, store) = store_with_fixture();
    assert_eq!(store.load(""), None);
    assert_eq!(store.load("   "), None);
}

#[test]
fn a_missing_file_loads_nothing() {
    let (_dir, path, store) = empty_store();
    assert_eq!(store.load("conn-1111"), None);
    assert!(!path.exists(), "loading creates nothing");
}

#[test]
fn a_file_that_is_not_json_loads_nothing_and_is_left_alone() {
    let (_dir, path, store) = empty_store();
    fs::write(&path, "{ not json").unwrap();
    assert_eq!(store.load("conn-1111"), None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
}

#[test]
fn a_file_that_is_not_an_object_loads_nothing() {
    let (_dir, path, store) = empty_store();
    fs::write(&path, "[1,2,3]").unwrap();
    assert_eq!(store.load("conn-1111"), None);
}

#[test]
fn a_saved_null_loads_as_nothing() {
    let (_dir, path, store) = empty_store();
    fs::write(&path, r#"{"conn-1111":null}"#).unwrap();
    assert_eq!(store.load("conn-1111"), None);
}

// ---- save ----

#[test]
fn a_saved_entry_loads_back() {
    let (_dir, _path, store) = empty_store();
    let data = json!({ "tree": { "name": "media", "path": "/mnt/user/media", "sizeKb": 5, "children": [] }, "scanMeta": { "totalFolders": 0, "elapsedMs": 3, "scannedAt": 1766000000000u64 } });
    assert!(store.save("conn-1111", data.clone()));
    assert_eq!(store.load("conn-1111"), Some(data));
}

#[test]
fn saving_creates_the_file_when_there_is_none() {
    let (_dir, path, store) = empty_store();
    assert!(store.save("c1", json!({ "tree": null })));
    assert_eq!(file_value(&path), json!({ "c1": { "tree": null } }));
}

#[test]
fn saving_one_connection_keeps_every_other_entry_exactly() {
    let (_dir, path, store) = store_with_fixture();
    assert!(store.save("conn-3333", json!({ "tree": { "name": "new" }, "scanMeta": {} })));
    let saved = file_value(&path);
    let original = fixture_value();
    assert_eq!(saved["conn-1111"], original["conn-1111"]);
    assert_eq!(saved["conn-2222"], original["conn-2222"]);
    assert_eq!(saved["conn-3333"], json!({ "tree": { "name": "new" }, "scanMeta": {} }));
}

#[test]
fn saving_replaces_that_connections_entry_only() {
    let (_dir, path, store) = store_with_fixture();
    assert!(store.save("conn-1111", json!({ "tree": { "name": "fresh" } })));
    let saved = file_value(&path);
    assert_eq!(saved["conn-1111"], json!({ "tree": { "name": "fresh" } }));
    assert_eq!(saved["conn-2222"], fixture_value()["conn-2222"]);
}

#[test]
fn unknown_keys_and_key_order_inside_an_entry_survive_a_save() {
    let (_dir, path, store) = store_with_fixture();
    let data: Value =
        serde_json::from_str(r#"{"zeta":1,"tree":{"name":"x","children":[],"extra":{"deep":[1,2]}},"alpha":true}"#).unwrap();
    assert!(store.save("conn-1111", data));
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(r#""conn-1111":{"zeta":1,"tree":{"name":"x","children":[],"extra":{"deep":[1,2]}},"alpha":true}"#));
    let first = text.find("conn-1111").unwrap();
    let second = text.find("conn-2222").unwrap();
    assert!(first < second, "existing connections keep their order");
}

#[test]
fn a_top_level_key_that_is_not_a_connection_is_kept() {
    let (_dir, path, store) = empty_store();
    fs::write(&path, r#"{"conn-1111":{"tree":1},"_meta":{"note":"kept"}}"#).unwrap();
    assert!(store.save("conn-2222", json!({ "tree": 2 })));
    assert_eq!(file_value(&path)["_meta"], json!({ "note": "kept" }));
}

#[test]
fn the_file_is_written_compact_as_the_electron_build_writes_it() {
    let (_dir, path, store) = empty_store();
    assert!(store.save("c1", json!({ "tree": { "children": [] } })));
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains('\n') && !text.contains("  "), "no pretty printing: {text}");
}

#[test]
fn a_blank_connection_id_is_refused_and_writes_nothing() {
    let (_dir, path, store) = empty_store();
    assert!(!store.save("", json!({ "tree": 1 })));
    assert!(!store.save("  ", json!({ "tree": 1 })));
    assert!(!path.exists());
}

#[test]
fn a_cache_that_is_not_json_is_replaced_by_the_new_entry() {
    let (_dir, path, store) = empty_store();
    fs::write(&path, "{ not json").unwrap();
    assert!(store.save("c1", json!({ "tree": 1 })));
    assert_eq!(file_value(&path), json!({ "c1": { "tree": 1 } }));
}

#[test]
fn saving_leaves_no_temporary_file_behind() {
    let (dir, _path, store) = store_with_fixture();
    assert!(store.save("conn-3333", json!({ "tree": 3 })));
    assert!(store.save("conn-3333", json!({ "tree": 4 })));
    let names: Vec<String> =
        fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names, [SIZE_CACHE_FILE]);
}

#[test]
fn a_save_that_cannot_be_written_is_reported_not_swallowed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = SizeCacheStore::new(dir.path().join("missing-folder").join(SIZE_CACHE_FILE));
    assert!(!store.save("c1", json!({ "tree": 1 })));
    assert_eq!(store.load("c1"), None);
}

#[test]
fn concurrent_saves_never_lose_each_others_entries() {
    let (_dir, path, store) = store_with_fixture();
    let store = Arc::new(store);
    let handles: Vec<_> = (0..8)
        .map(|index| {
            let store = store.clone();
            std::thread::spawn(move || {
                assert!(store.save(&format!("conn-t{index}"), json!({ "tree": { "name": format!("t{index}") } })));
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("saver thread");
    }
    let saved = file_value(&path);
    for index in 0..8 {
        assert_eq!(saved[format!("conn-t{index}")], json!({ "tree": { "name": format!("t{index}") } }));
    }
    assert_eq!(saved["conn-1111"], fixture_value()["conn-1111"]);
}

#[test]
fn a_large_tree_round_trips() {
    let (_dir, _path, store) = empty_store();
    let children: Vec<Value> = (0..2000)
        .map(|index| json!({ "name": format!("d{index}"), "path": format!("/mnt/data/d{index}"), "type": "dir", "sizeKb": index, "children": [] }))
        .collect();
    let data = json!({ "tree": { "name": "data", "path": "/mnt/data", "sizeKb": 1, "children": children }, "scanMeta": { "totalFolders": 2000, "elapsedMs": 1, "scannedAt": 1 } });
    assert!(store.save("big", data.clone()));
    assert_eq!(store.load("big"), Some(data));
}

#[test]
fn names_with_non_ascii_characters_round_trip() {
    let (_dir, _path, store) = empty_store();
    let data = json!({ "tree": { "name": "Fotos de verano", "path": "/mnt/data/Fot\u{f3}s \u{4e2d}\u{6587}", "children": [] } });
    assert!(store.save("c1", data.clone()));
    assert_eq!(store.load("c1"), Some(data));
}

// ---- payload ----

#[test]
fn the_save_handler_answers_ok_or_not() {
    assert_eq!(save_payload(true), json!({ "ok": true }));
    assert_eq!(save_payload(false), json!({ "ok": false }));
}
