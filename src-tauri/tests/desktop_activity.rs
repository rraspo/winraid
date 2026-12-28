//! Acceptance tests for the activity feed, mirroring
//! `electron/activity.test.js` case for case, plus the shared on-disk format,
//! truncated and corrupt files, and the `activity:*` argument handling in
//! `electron/main.js`.

mod desktop_common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};
use winraid_lib::desktop::activity::{activity_file, reveal_target, tail_count, ActivityStore, ACTIVITY_CAP};

use desktop_common::*;

fn memory_store() -> ActivityStore {
    ActivityStore::in_memory(FixedClock::at(EVENING_CST_MS, CST))
}

fn titles(entries: &[Value]) -> Vec<String> {
    entries.iter().map(|entry| entry["title"].as_str().unwrap_or_default().to_string()).collect()
}

fn read_entries(file: &Path) -> Vec<Value> {
    let raw: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    raw["entries"].as_array().unwrap().clone()
}

// ---------------------------------------------------------------------------
// activity.test.js: "activity store"
// ---------------------------------------------------------------------------

// "stamps id + ts and stores the entry"
#[test]
fn stamps_id_and_ts_and_stores_the_entry() {
    let mut store = memory_store();
    let entry = store.push(json!({ "type": "delete", "level": "info", "title": "Deleted x" }));
    assert!(entry["id"].is_u64());
    assert_eq!(entry["ts"], json!(EVENING_CST_MS));
    assert_eq!(store.tail(10).len(), 1);
    assert_eq!(store.tail(10)[0]["title"], "Deleted x");
    assert_eq!(store.tail(10)[0]["type"], "delete");
}

// "returns entries most-recent-first"
#[test]
fn returns_entries_most_recent_first() {
    let mut store = memory_store();
    store.push(json!({ "title": "first" }));
    store.push(json!({ "title": "second" }));
    assert_eq!(titles(&store.tail(10)), ["second", "first"]);
}

// "assigns increasing ids"
#[test]
fn assigns_increasing_ids() {
    let mut store = memory_store();
    let a = store.push(json!({ "title": "a" }));
    let b = store.push(json!({ "title": "b" }));
    assert!(b["id"].as_u64().unwrap() > a["id"].as_u64().unwrap());
}

// "caps the buffer, dropping the oldest"
#[test]
fn caps_the_buffer_dropping_the_oldest() {
    let mut store = memory_store();
    for index in 0..ACTIVITY_CAP + 5 {
        store.push(json!({ "title": format!("t{index}") }));
    }
    let all = store.tail(ACTIVITY_CAP + 100);
    assert_eq!(all.len(), ACTIVITY_CAP);
    assert_eq!(all[0]["title"], format!("t{}", ACTIVITY_CAP + 4));
    assert!(!titles(&all).iter().any(|title| title == "t0"));
}

// "sends activity:entry through the injected sender": here push returns the
// stamped entry and the shell emits it as the activity:entry payload.
#[test]
fn push_returns_the_stamped_entry_the_shell_emits_as_activity_entry() {
    let mut store = memory_store();
    let entry = store.push(json!({ "title": "ping" }));
    assert_eq!(entry["title"], "ping");
    assert_eq!(store.tail(1)[0], entry);
}

// "clearActivity empties the buffer"
#[test]
fn clear_empties_the_buffer() {
    let mut store = memory_store();
    store.push(json!({ "title": "x" }));
    store.clear();
    assert!(store.tail(10).is_empty());
}

#[test]
fn an_id_or_ts_in_the_pushed_entry_is_overwritten_by_the_stamp() {
    let mut store = memory_store();
    let first = store.push(json!({ "title": "a" }));
    let second = store.push(json!({ "title": "b", "id": 999, "ts": 1 }));
    assert_eq!(second["id"].as_u64().unwrap(), first["id"].as_u64().unwrap() + 1);
    assert_eq!(second["ts"], json!(EVENING_CST_MS));
}

#[test]
fn a_tail_shorter_than_the_history_returns_the_newest() {
    let mut store = memory_store();
    for title in ["a", "b", "c"] {
        store.push(json!({ "title": title }));
    }
    assert_eq!(titles(&store.tail(2)), ["c", "b"]);
}

#[test]
fn flushing_an_in_memory_store_is_a_no_op() {
    let mut store = memory_store();
    store.push(json!({ "title": "x" }));
    store.flush().expect("nothing to write");
}

// ---------------------------------------------------------------------------
// activity.test.js: "activity persistence"
// ---------------------------------------------------------------------------

// "reads back what was recorded before a restart, newest first"
#[test]
fn reads_back_what_was_recorded_before_a_restart_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let clock = FixedClock::at(EVENING_CST_MS, CST);

    let mut store = ActivityStore::open(&file, clock.clone());
    store.push(json!({ "title": "first" }));
    store.push(json!({ "title": "second" }));
    store.flush().unwrap();

    let reopened = ActivityStore::open(&file, clock);
    assert_eq!(titles(&reopened.tail(10)), ["second", "first"]);
}

// "keeps ids increasing across a restart so entries never collide"
#[test]
fn keeps_ids_increasing_across_a_restart_so_entries_never_collide() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let clock = FixedClock::at(EVENING_CST_MS, CST);

    let mut store = ActivityStore::open(&file, clock.clone());
    let before = store.push(json!({ "title": "before" }));
    store.flush().unwrap();

    let mut reopened = ActivityStore::open(&file, clock);
    let after = reopened.push(json!({ "title": "after" }));
    assert!(after["id"].as_u64().unwrap() > before["id"].as_u64().unwrap());
}

// "clearing the history empties the file too"
#[test]
fn clearing_the_history_empties_the_file_too() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let clock = FixedClock::at(EVENING_CST_MS, CST);

    let mut store = ActivityStore::open(&file, clock.clone());
    store.push(json!({ "title": "x" }));
    store.clear();
    store.flush().unwrap();

    assert!(ActivityStore::open(&file, clock).tail(10).is_empty());
    assert_eq!(read_entries(&file), Vec::<Value>::new());
}

// "starts empty when the file is missing or corrupt"
#[test]
fn starts_empty_when_the_file_is_missing_or_corrupt() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let clock = FixedClock::at(EVENING_CST_MS, CST);

    assert!(ActivityStore::open(&file, clock.clone()).tail(10).is_empty(), "missing file");

    fs::write(&file, "{ not json").unwrap();
    let mut store = ActivityStore::open(&file, clock);
    assert!(store.tail(10).is_empty());
    let entry = store.push(json!({ "title": "still works" }));
    assert_eq!(entry["title"], "still works");
}

// "writes the file atomically, never leaving a half-written history behind"
#[test]
fn writes_the_file_atomically_never_leaving_a_half_written_history_behind() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");

    let mut store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    store.push(json!({ "title": "x" }));
    store.flush().unwrap();

    assert!(!dir.path().join("activity.json.tmp").exists());
    assert_eq!(read_entries(&file).len(), 1);
}

// ---------------------------------------------------------------------------
// Shared on-disk format and damaged files
// ---------------------------------------------------------------------------

#[test]
fn the_history_lives_in_activity_json_under_user_data() {
    let user_data = Path::new("C:\\Users\\someone\\AppData\\Roaming\\WinRaid");
    assert_eq!(activity_file(user_data), user_data.join("activity.json"));
}

#[test]
fn the_file_holds_entries_oldest_first_in_the_electron_shape() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let mut store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    store.push(json!({ "type": "upload", "level": "info", "title": "first", "nav": null }));
    store.push(json!({ "type": "upload", "level": "info", "title": "second", "nav": null }));
    store.flush().unwrap();

    let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(raw.as_object().unwrap().keys().collect::<Vec<_>>(), ["entries"]);
    let entries = raw["entries"].as_array().unwrap();
    assert_eq!(titles(entries), ["first", "second"]);
    assert_eq!(entries[0]["ts"], json!(EVENING_CST_MS));
    assert!(entries[0]["nav"].is_null());
}

#[test]
fn a_history_written_by_the_electron_build_is_read_with_its_unknown_keys_kept() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    fs::write(
        &file,
        r#"{"entries":[{"type":"move","level":"info","connectionId":"c1","title":"Moved a.jpg","detail":"→ /media/b","nav":{"kind":"remote","path":"/media/b","highlight":"a.jpg"},"futureField":{"x":1},"id":41,"ts":1700000000000}]}"#,
    )
    .unwrap();

    let mut store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    let read = store.tail(10);
    assert_eq!(read.len(), 1);
    assert_eq!(read[0]["futureField"], json!({ "x": 1 }));
    assert_eq!(read[0]["nav"]["highlight"], "a.jpg");

    let next = store.push(json!({ "title": "next" }));
    assert_eq!(next["id"], json!(42));
    store.flush().unwrap();
    assert_eq!(read_entries(&file)[0]["futureField"], json!({ "x": 1 }));
}

#[test]
fn a_truncated_file_loads_as_an_empty_history_and_is_left_alone_until_a_change() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let truncated = r#"{"entries":[{"title":"a","id":1,"ts":1},{"title":"b","id":2,"#;
    fs::write(&file, truncated).unwrap();

    let store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    assert!(store.tail(10).is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), truncated, "loading never writes");
}

#[test]
fn entries_that_are_not_an_array_load_as_an_empty_history() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    for content in [r#"{"entries":{"0":{"title":"a"}}}"#, r#"[{"title":"a"}]"#, "null", ""] {
        fs::write(&file, content).unwrap();
        assert!(ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST)).tail(10).is_empty(), "{content:?}");
    }
}

#[test]
fn only_the_newest_cap_entries_are_loaded_from_an_oversized_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    let entries: Vec<Value> = (1..=ACTIVITY_CAP as u64 + 100).map(|id| json!({ "title": format!("t{id}"), "id": id, "ts": id })).collect();
    fs::write(&file, serde_json::to_string(&json!({ "entries": entries })).unwrap()).unwrap();

    let store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    let all = store.tail(ACTIVITY_CAP + 100);
    assert_eq!(all.len(), ACTIVITY_CAP);
    assert_eq!(all[0]["title"], format!("t{}", ACTIVITY_CAP + 100));
    assert_eq!(all[ACTIVITY_CAP - 1]["title"], "t101");
}

#[test]
fn ids_continue_above_the_largest_numeric_id_even_with_damaged_ids() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("activity.json");
    fs::write(&file, r#"{"entries":[{"title":"a","id":3},{"title":"b","id":"x"},{"title":"c","id":9},{"title":"d"}]}"#).unwrap();

    let mut store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    assert_eq!(store.tail(10).len(), 4);
    assert_eq!(store.push(json!({ "title": "e" }))["id"], json!(10));
}

#[test]
fn a_failed_write_is_reported_instead_of_panicking() {
    // The history file's folder does not exist, so the temporary file cannot
    // be created.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("missing-folder").join("activity.json");
    let mut store = ActivityStore::open(&file, FixedClock::at(EVENING_CST_MS, CST));
    store.push(json!({ "title": "x" }));
    assert!(store.flush().is_err());
    assert_eq!(store.tail(10).len(), 1, "the in-memory history survives a failed write");
}

// ---------------------------------------------------------------------------
// activity:tail and activity:reveal arguments
// ---------------------------------------------------------------------------

#[test]
fn the_tail_count_defaults_to_fifty_like_number_n_or_fifty() {
    assert_eq!(tail_count(None), 50);
    assert_eq!(tail_count(Some(&json!(10))), 10);
    assert_eq!(tail_count(Some(&json!(7.9))), 7);
    assert_eq!(tail_count(Some(&json!(0))), 50);
    assert_eq!(tail_count(Some(&json!(-3))), 50);
    assert_eq!(tail_count(Some(&json!("abc"))), 50);
    assert_eq!(tail_count(Some(&json!(null))), 50);
}

#[test]
fn reveal_needs_a_non_blank_path() {
    assert_eq!(reveal_target(Some(&json!("C:\\sync"))), Some("C:\\sync"));
    assert_eq!(reveal_target(Some(&json!("   "))), None);
    assert_eq!(reveal_target(Some(&json!(""))), None);
    assert_eq!(reveal_target(Some(&json!(5))), None);
    assert_eq!(reveal_target(None), None);
}
