//! Acceptance tests for the cut/copy clipboard, mirroring
//! `electron/clipboard.test.js`, plus the `clipboard:set` argument checks and
//! the `clipboard:get` payload shape.

use serde_json::{json, Value};
use winraid_lib::remote::clipboard::{
    parse_clipboard_set, should_clear_clipboard_for_connections_change, ClipboardEntry, ClipboardMode, ClipboardStore,
};

fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|path| path.to_string()).collect()
}

fn entry(mode: ClipboardMode, connection_id: &str, list: &[&str]) -> ClipboardEntry {
    ClipboardEntry { mode, connection_id: connection_id.into(), paths: paths(list) }
}

// ---------------------------------------------------------------------------
// createClipboardStore
// ---------------------------------------------------------------------------

// 'starts empty'
#[test]
fn starts_empty() {
    assert_eq!(ClipboardStore::new().get(), None);
}

// 'records mode, connectionId and the paths'
#[test]
fn records_mode_connection_id_and_the_paths() {
    let store = ClipboardStore::new();
    store.set(ClipboardMode::Cut, "conn-1", &paths(&["/mnt/user/data/a.jpg", "/mnt/user/data/b.jpg"]));
    assert_eq!(store.get(), Some(entry(ClipboardMode::Cut, "conn-1", &["/mnt/user/data/a.jpg", "/mnt/user/data/b.jpg"])));
}

// 'accepts copy mode'
#[test]
fn accepts_copy_mode() {
    let store = ClipboardStore::new();
    store.set(ClipboardMode::Copy, "conn-1", &paths(&["/mnt/user/data/a.jpg"]));
    assert_eq!(store.get().unwrap().mode, ClipboardMode::Copy);
}

// 'takes a defensive copy of the paths array'
#[test]
fn takes_a_defensive_copy_of_the_paths() {
    let store = ClipboardStore::new();
    let mut list = paths(&["/mnt/user/data/a.jpg"]);
    store.set(ClipboardMode::Cut, "conn-1", &list);
    list.push("/mnt/user/data/b.jpg".into());
    assert_eq!(store.get().unwrap().paths, paths(&["/mnt/user/data/a.jpg"]));
}

// 'a second set replaces the first entirely'
#[test]
fn a_second_set_replaces_the_first_entirely() {
    let store = ClipboardStore::new();
    store.set(ClipboardMode::Cut, "conn-1", &paths(&["/a"]));
    store.set(ClipboardMode::Copy, "conn-2", &paths(&["/b", "/c"]));
    assert_eq!(store.get(), Some(entry(ClipboardMode::Copy, "conn-2", &["/b", "/c"])));
}

// 'clear empties the buffer'
#[test]
fn clear_empties_the_buffer() {
    let store = ClipboardStore::new();
    store.set(ClipboardMode::Cut, "conn-1", &paths(&["/a"]));
    store.clear();
    assert_eq!(store.get(), None);
}

// 'clearing an already-empty store is a no-op'
#[test]
fn clearing_an_already_empty_store_is_a_no_op() {
    let store = ClipboardStore::new();
    store.clear();
    assert_eq!(store.get(), None);
}

// 'two stores never share state'
#[test]
fn two_stores_never_share_state() {
    let first = ClipboardStore::new();
    let second = ClipboardStore::new();
    first.set(ClipboardMode::Cut, "conn-1", &paths(&["/a"]));
    assert_eq!(second.get(), None);
}

#[test]
fn the_store_can_be_shared_across_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ClipboardStore>();
    let store = std::sync::Arc::new(ClipboardStore::new());
    let writer = store.clone();
    std::thread::spawn(move || writer.set(ClipboardMode::Copy, "conn-9", &paths(&["/x"]))).join().unwrap();
    assert_eq!(store.get(), Some(entry(ClipboardMode::Copy, "conn-9", &["/x"])));
}

#[test]
fn an_entry_serialises_to_the_clipboard_get_shape() {
    assert_eq!(
        serde_json::to_value(entry(ClipboardMode::Cut, "conn-1", &["/a"])).unwrap(),
        json!({ "mode": "cut", "connectionId": "conn-1", "paths": ["/a"] })
    );
}

// ---------------------------------------------------------------------------
// shouldClearClipboardForConnectionsChange
// ---------------------------------------------------------------------------

fn conn() -> Value {
    json!({
        "id": "conn-1", "name": "Atlas", "type": "sftp",
        "sftp": { "host": "10.0.0.1", "port": 22, "username": "nas", "remotePath": "/mnt/user/data" }
    })
}

fn clip() -> ClipboardEntry {
    entry(ClipboardMode::Cut, "conn-1", &["/mnt/user/data/a.jpg"])
}

fn edited(field: &str, value: Value) -> Value {
    let mut connection = conn();
    connection["sftp"][field] = value;
    connection
}

// 'is false with an empty clipboard, whatever the connection change'
#[test]
fn is_false_with_an_empty_clipboard() {
    assert!(!should_clear_clipboard_for_connections_change(None, &json!([conn()]), &json!([])));
}

// 'is false when the owning connection is unchanged'
#[test]
fn is_false_when_the_owning_connection_is_unchanged() {
    assert!(!should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([conn()])));
}

// 'is false when a different connection is edited or removed'
#[test]
fn is_false_when_a_different_connection_is_edited_or_removed() {
    let other_old = json!({ "id": "conn-2", "type": "sftp", "sftp": { "host": "nas.local" } });
    let other_new = json!({ "id": "conn-2", "type": "sftp", "sftp": { "host": "nas2.local" } });
    assert!(!should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn(), other_old.clone()]), &json!([conn(), other_new])));
    assert!(!should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn(), other_old]), &json!([conn()])));
}

// 'is true when the owning connection is deleted'
#[test]
fn is_true_when_the_owning_connection_is_deleted() {
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([])));
}

// 'is true when the owning connection's host changes'
#[test]
fn is_true_when_the_owning_connections_host_changes() {
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([edited("host", json!("10.0.0.2"))])));
}

// 'is true when the owning connection's remote root changes'
#[test]
fn is_true_when_the_owning_connections_remote_root_changes() {
    assert!(should_clear_clipboard_for_connections_change(
        Some(&clip()),
        &json!([conn()]),
        &json!([edited("remotePath", json!("/mnt/user/other"))])
    ));
}

// 'is true when the owning connection's credentials change'
#[test]
fn is_true_when_the_owning_connections_credentials_change() {
    assert!(should_clear_clipboard_for_connections_change(
        Some(&clip()),
        &json!([conn()]),
        &json!([edited("username", json!("other-user"))])
    ));
}

#[test]
fn a_port_or_type_change_clears_and_a_rename_does_not() {
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([edited("port", json!(2222))])));
    let mut retyped = conn();
    retyped["type"] = json!("smb");
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([retyped])));
    let mut renamed = conn();
    renamed["name"] = json!("Atlas (renamed)");
    renamed["sftp"]["password"] = json!("changed");
    assert!(!should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &json!([renamed])));
}

#[test]
fn a_connection_appearing_under_the_entrys_id_clears_it_and_bad_lists_read_as_empty() {
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([]), &json!([conn()])));
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &json!([conn()]), &Value::Null));
    assert!(should_clear_clipboard_for_connections_change(Some(&clip()), &Value::Null, &json!([])));
    assert!(!should_clear_clipboard_for_connections_change(None, &Value::Null, &Value::Null));
}

// ---------------------------------------------------------------------------
// clipboard:set argument checks
// ---------------------------------------------------------------------------

#[test]
fn a_valid_clipboard_set_becomes_an_entry() {
    assert_eq!(
        parse_clipboard_set(&json!("copy"), &json!("conn-1"), &json!(["/mnt/user/data/a.jpg", "/mnt/user/data/b c.jpg"])),
        Ok(entry(ClipboardMode::Copy, "conn-1", &["/mnt/user/data/a.jpg", "/mnt/user/data/b c.jpg"]))
    );
}

#[test]
fn a_clipboard_set_is_refused_like_the_handler() {
    let good = json!(["/mnt/user/data/a.jpg"]);
    let cases: Vec<(Value, Value, Value, &str)> = vec![
        (json!("move"), json!("conn-1"), good.clone(), "Invalid clipboard mode"),
        (json!("CUT"), json!("conn-1"), good.clone(), "Invalid clipboard mode"),
        (Value::Null, json!("conn-1"), good.clone(), "Invalid clipboard mode"),
        (json!("cut"), json!(""), good.clone(), "Invalid connectionId"),
        (json!("cut"), json!("   "), good.clone(), "Invalid connectionId"),
        (json!("cut"), json!(1), good.clone(), "Invalid connectionId"),
        (json!("cut"), json!("conn-1"), json!([]), "Invalid clipboard paths"),
        (json!("cut"), json!("conn-1"), json!("/a"), "Invalid clipboard paths"),
        (json!("cut"), json!("conn-1"), json!(["/a", 5]), "Invalid clipboard paths"),
        (json!("cut"), json!("conn-1"), json!(["/a", "relative"]), "Invalid clipboard paths"),
        (json!("cut"), json!("conn-1"), json!(["/a/../../etc/passwd"]), "Invalid clipboard paths"),
        (json!("cut"), json!("conn-1"), json!(["/a\u{0}b"]), "Invalid clipboard paths"),
    ];
    for (mode, connection_id, list, message) in cases {
        assert_eq!(parse_clipboard_set(&mode, &connection_id, &list), Err(message.to_string()), "{mode} {connection_id} {list}");
    }
}
