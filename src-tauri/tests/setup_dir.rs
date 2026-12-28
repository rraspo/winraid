//! Acceptance tests for the remote-folder picker of the connection editor
//! (`ssh:list-dir`, `ssh:mkdir`) on a connection that is not saved yet.

mod remote_common;
mod setup_common;

use std::time::{Duration, Instant};

use remote_common::*;
use serde_json::{json, Value};
use setup_common::*;
use winraid_lib::remote::ssh::host_key_changed_message;
use winraid_lib::setup::dir::{list_dir, make_dir};
use winraid_lib::setup::HANDSHAKE_TIMEOUT_MESSAGE;

const ROOT: &str = "/mnt/user/media";

fn cfg_in(folder: &str) -> Value {
    cfg_with("remotePath", json!(folder))
}

fn entry(name: &str, kind: &str) -> Value {
    json!({ "name": name, "type": kind })
}

// ---------------------------------------------------------------------------
// ssh:list-dir
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lists_the_folder_directories_first_in_the_browsers_name_order_without_dot_names() {
    let nas = FakeNas::new();
    nas.dir(&format!("{ROOT}/Zeta")).dir(&format!("{ROOT}/alpha")).dir(&format!("{ROOT}/.cache"));
    nas.file(&format!("{ROOT}/b.txt"), "b").file(&format!("{ROOT}/A.txt"), "a").file(&format!("{ROOT}/.hidden"), "h");
    let connector = FakeConnector::serving(&nas);

    let reply = list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await;

    assert_eq!(
        reply,
        json!({ "ok": true, "entries": [
            entry("alpha", "dir"), entry("Zeta", "dir"), entry("A.txt", "file"), entry("b.txt", "file")
        ] })
    );
}

#[tokio::test]
async fn reads_only_the_one_folder_and_hangs_up_afterwards() {
    let nas = FakeNas::new();
    nas.dir(&format!("{ROOT}/sub")).file(&format!("{ROOT}/sub/deep.txt"), "x");
    let connector = FakeConnector::serving(&nas);

    list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await;

    assert_eq!(nas.calls(), [format!("readdir {ROOT}")]);
    assert_eq!((connector.connects(), connector.closes()), (1, 1));
}

#[tokio::test]
async fn an_empty_folder_lists_as_no_entries() {
    let nas = FakeNas::new();
    nas.dir(ROOT);
    let connector = FakeConnector::serving(&nas);

    assert_eq!(list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await, json!({ "ok": true, "entries": [] }));
}

#[tokio::test]
async fn a_candidate_without_a_folder_lists_the_root() {
    for folder in [None, Some(json!("")), Some(Value::Null)] {
        let nas = FakeNas::new();
        nas.dir("/mnt").file("/readme.txt", "r");
        let connector = FakeConnector::serving(&nas);
        let candidate = match &folder {
            Some(value) => cfg_with("remotePath", value.clone()),
            None => cfg(),
        };

        let reply = list_dir(&connector, &candidate, LONG_TIMEOUT).await;

        assert_eq!(
            reply,
            json!({ "ok": true, "entries": [entry("mnt", "dir"), entry("readme.txt", "file")] }),
            "{folder:?}"
        );
        assert_eq!(nas.calls(), ["readdir /"], "{folder:?}");
    }
}

#[tokio::test]
async fn a_folder_that_is_not_a_safe_absolute_path_is_refused_before_dialling() {
    for folder in ["relative/path", "/mnt/../etc", "/mnt/user/..", "../etc", "/mnt/a\0b", "C:\\Users"] {
        let nas = FakeNas::new();
        let connector = FakeConnector::serving(&nas);

        let reply = list_dir(&connector, &cfg_in(folder), LONG_TIMEOUT).await;

        assert_eq!(reply, failure_reply("Invalid remote path"), "{folder:?}");
        assert_eq!(connector.connects(), 0, "{folder:?}");
        assert!(nas.calls().is_empty(), "{folder:?}");
    }
}

#[tokio::test]
async fn an_invalid_candidate_is_refused_with_its_message_before_dialling() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    let reply = list_dir(&connector, &json!({ "host": "nas.local", "port": 0, "username": "admin" }), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("cfg.port must be an integer between 1 and 65535"));
    assert_eq!(list_dir(&connector, &json!([]), LONG_TIMEOUT).await, failure_reply("cfg must be a plain object"));
    assert_eq!(connector.connects(), 0);
}

#[tokio::test]
async fn a_folder_that_does_not_exist_replies_with_the_servers_message_and_still_hangs_up() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    let reply = list_dir(&connector, &cfg_in(&format!("{ROOT}/gone")), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("No such file"));
    assert_eq!(connector.closes(), 1);
}

#[tokio::test]
async fn a_folder_the_user_may_not_read_replies_with_the_servers_message() {
    let nas = FakeNas::new();
    nas.dir(ROOT).fail(Op::ReadDir, ROOT, permission_denied());
    let connector = FakeConnector::serving(&nas);

    let reply = list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("Permission denied"));
    assert_eq!(connector.closes(), 1);
}

#[tokio::test]
async fn a_failed_login_while_listing_replies_with_the_message_and_never_a_code() {
    let message = host_key_changed_message("nas.local", "SHA256:pinned", "SHA256:presented");
    let connector = FakeConnector::failing(&message);

    let reply = list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply(&message));
    assert_eq!(connector.closes(), 0);
}

#[tokio::test]
async fn an_unreachable_host_while_listing_replies_with_the_transports_message() {
    let connector = FakeConnector::refused("connect ECONNREFUSED 10.0.0.1:22");

    let reply = list_dir(&connector, &cfg_in(ROOT), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("connect ECONNREFUSED 10.0.0.1:22"));
}

#[tokio::test]
async fn a_host_that_never_answers_while_listing_times_out() {
    let connector = FakeConnector::hanging();
    let started = Instant::now();

    let reply = tokio::time::timeout(Duration::from_secs(20), list_dir(&connector, &cfg_in(ROOT), SHORT_TIMEOUT))
        .await
        .expect("list_dir must give up by itself");

    assert_eq!(reply, failure_reply(HANDSHAKE_TIMEOUT_MESSAGE));
    assert!(started.elapsed() >= SHORT_TIMEOUT);
}

// ---------------------------------------------------------------------------
// ssh:mkdir
// ---------------------------------------------------------------------------

#[tokio::test]
async fn creates_the_folder_and_hangs_up() {
    let nas = FakeNas::new();
    nas.dir(ROOT);
    let connector = FakeConnector::serving(&nas);

    let reply = make_dir(&connector, &cfg(), &json!(format!("{ROOT}/New folder")), LONG_TIMEOUT).await;

    assert_eq!(reply, json!({ "ok": true }));
    assert!(nas.is_dir(&format!("{ROOT}/New folder")));
    assert_eq!(nas.calls(), [format!("mkdir {ROOT}/New folder")]);
    assert_eq!((connector.connects(), connector.closes()), (1, 1));
}

#[tokio::test]
async fn a_path_that_is_not_a_string_or_is_empty_is_refused_first_even_for_a_bad_candidate() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    for dir_path in [Value::Null, json!(""), json!(42), json!(["/a"])] {
        let reply = make_dir(&connector, &Value::Null, &dir_path, LONG_TIMEOUT).await;
        assert_eq!(reply, failure_reply("Invalid path"), "{dir_path}");
    }
    assert_eq!(connector.connects(), 0);
}

#[tokio::test]
async fn a_path_that_is_not_a_safe_absolute_path_is_refused_before_dialling() {
    for dir_path in ["relative", "/mnt/../etc/new", "/mnt/a\0b", "..", "C:\\new"] {
        let nas = FakeNas::new();
        let connector = FakeConnector::serving(&nas);

        let reply = make_dir(&connector, &cfg(), &json!(dir_path), LONG_TIMEOUT).await;

        assert_eq!(reply, failure_reply("Invalid remote path"), "{dir_path:?}");
        assert_eq!(connector.connects(), 0, "{dir_path:?}");
        assert!(nas.calls().is_empty(), "{dir_path:?}");
    }
}

#[tokio::test]
async fn an_invalid_candidate_is_refused_with_its_message_once_the_path_is_fine() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    let reply = make_dir(&connector, &cfg_with("username", json!("")), &json!("/mnt/new"), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("cfg.username must be a non-empty string"));
    assert_eq!(connector.connects(), 0);
}

#[tokio::test]
async fn a_folder_that_already_exists_replies_with_the_servers_message_and_changes_nothing() {
    let nas = FakeNas::new();
    nas.dir(&format!("{ROOT}/Photos")).file(&format!("{ROOT}/Photos/a.jpg"), "a");
    let before = nas.paths();
    let connector = FakeConnector::serving(&nas);

    let reply = make_dir(&connector, &cfg(), &json!(format!("{ROOT}/Photos")), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("Failure"));
    assert_eq!(nas.paths(), before);
    assert_eq!(connector.closes(), 1);
}

#[tokio::test]
async fn a_folder_whose_parent_is_missing_is_not_created_at_all() {
    let nas = FakeNas::new();
    let before = nas.paths();
    let connector = FakeConnector::serving(&nas);

    let reply = make_dir(&connector, &cfg(), &json!("/mnt/user/media/new"), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("No such file"));
    assert_eq!(nas.paths(), before, "mkdir creates one level, never the parents");
    assert_eq!(connector.closes(), 1);
}

#[tokio::test]
async fn a_folder_the_user_may_not_create_replies_with_the_servers_message() {
    let nas = FakeNas::new();
    nas.dir(ROOT).fail(Op::Mkdir, "*", permission_denied());
    let connector = FakeConnector::serving(&nas);

    let reply = make_dir(&connector, &cfg(), &json!(format!("{ROOT}/new")), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("Permission denied"));
    assert!(!nas.exists(&format!("{ROOT}/new")));
}

#[tokio::test]
async fn a_failed_login_while_creating_replies_with_the_message_only() {
    let connector = FakeConnector::failing("All configured authentication methods failed");

    let reply = make_dir(&connector, &cfg(), &json!("/mnt/new"), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("All configured authentication methods failed"));
    assert_eq!(connector.closes(), 0);
}

#[tokio::test]
async fn an_unreadable_key_file_while_creating_replies_with_its_message_and_no_code() {
    let connector = FakeConnector::failing("Cannot read key file: no such file");

    let reply = make_dir(&connector, &cfg_with("keyPath", json!("~/.ssh/missing")), &json!("/mnt/new"), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("Cannot read key file: no such file"));
}

#[tokio::test]
async fn a_host_that_never_answers_while_creating_times_out() {
    let connector = FakeConnector::hanging();

    let reply = tokio::time::timeout(
        Duration::from_secs(20),
        make_dir(&connector, &cfg(), &json!("/mnt/new"), SHORT_TIMEOUT),
    )
    .await
    .expect("make_dir must give up by itself");

    assert_eq!(reply, failure_reply(HANDSHAKE_TIMEOUT_MESSAGE));
}
