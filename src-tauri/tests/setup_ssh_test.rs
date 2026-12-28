//! Acceptance tests for the connection test (`ssh:test`), the candidate
//! check it shares with the folder picker (`validateCfg`) and the failure
//! codes the connection editor reacts to. The NAS is the in-memory fake; the
//! connect/close counts show that a connection is never left open.

mod remote_common;
mod setup_common;

use std::time::{Duration, Instant};

use remote_common::*;
use serde_json::{json, Value};
use setup_common::*;
use winraid_lib::remote::ssh::host_key_changed_message;
use winraid_lib::setup::ssh_test::test_connection;
use winraid_lib::setup::{
    connect_within, failure_code, target_from_cfg, HANDSHAKE_TIMEOUT_MESSAGE, HOST_KEY_CHANGED, KEY_READ_FAILED,
    SETUP_CONNECT_TIMEOUT,
};

// ---------------------------------------------------------------------------
// validateCfg / target_from_cfg
// ---------------------------------------------------------------------------

const NOT_AN_OBJECT: &str = "cfg must be a plain object";
const BAD_HOST: &str = "cfg.host must be a non-empty string";
const BAD_PORT: &str = "cfg.port must be an integer between 1 and 65535";
const BAD_USERNAME: &str = "cfg.username must be a non-empty string";

fn refusal(candidate: &Value) -> String {
    match target_from_cfg(candidate) {
        Ok(target) => panic!("accepted {candidate}: {target:?}"),
        Err(message) => message,
    }
}

#[test]
fn a_candidate_that_is_not_an_object_is_refused() {
    for candidate in [Value::Null, json!([]), json!([{ "host": "nas.local" }]), json!("nas.local"), json!(22)] {
        assert_eq!(refusal(&candidate), NOT_AN_OBJECT, "{candidate}");
    }
}

#[test]
fn a_candidate_without_a_usable_host_is_refused() {
    for host in [Value::Null, json!(""), json!("   "), json!(7), json!(["nas.local"])] {
        assert_eq!(refusal(&cfg_with("host", host.clone())), BAD_HOST, "{host}");
    }
    assert_eq!(refusal(&cfg_without("host")), BAD_HOST);
}

#[test]
fn a_port_outside_one_to_65535_or_not_a_whole_number_is_refused() {
    for port in [json!(0), json!(65536), json!(-1), json!(22.5), json!("abc"), json!(""), json!("0"), json!("70000"), Value::Null] {
        assert_eq!(refusal(&cfg_with("port", port.clone())), BAD_PORT, "{port}");
    }
    assert_eq!(refusal(&cfg_without("port")), BAD_PORT);
}

#[test]
fn a_candidate_without_a_usable_username_is_refused() {
    for username in [Value::Null, json!(""), json!("  \t "), json!(true)] {
        assert_eq!(refusal(&cfg_with("username", username.clone())), BAD_USERNAME, "{username}");
    }
    assert_eq!(refusal(&cfg_without("username")), BAD_USERNAME);
}

#[test]
fn the_first_failing_check_wins_in_the_order_object_host_port_username() {
    assert_eq!(refusal(&json!({})), BAD_HOST);
    assert_eq!(refusal(&json!({ "host": "nas.local" })), BAD_PORT);
    assert_eq!(refusal(&json!({ "host": "nas.local", "port": 22 })), BAD_USERNAME);
    assert_eq!(refusal(&json!({ "host": "", "port": 0, "username": "" })), BAD_HOST);
    assert_eq!(refusal(&json!({ "host": "nas.local", "port": 0, "username": "" })), BAD_PORT);
}

#[test]
fn a_valid_candidate_becomes_the_target_to_connect_to() {
    let target = target_from_cfg(&json!({
        "host": "nas.local", "port": 2222, "username": "admin", "password": "secret", "keyPath": "~/.ssh/id_ed25519"
    }))
    .expect("valid");
    assert_eq!(target.host, "nas.local");
    assert_eq!(target.port, 2222);
    assert_eq!(target.username, "admin");
    assert_eq!(target.password.as_deref(), Some("secret"));
    assert_eq!(target.key_path.as_deref(), Some("~/.ssh/id_ed25519"));
}

#[test]
fn a_port_given_as_numeric_text_is_read_as_a_number() {
    assert_eq!(target_from_cfg(&cfg_with("port", json!("2222"))).unwrap().port, 2222);
    assert_eq!(target_from_cfg(&cfg_with("port", json!(65535))).unwrap().port, 65535);
    assert_eq!(target_from_cfg(&cfg_with("port", json!(1))).unwrap().port, 1);
}

#[test]
fn a_blank_or_missing_password_and_an_empty_key_path_mean_none() {
    for password in [json!(""), json!("   "), Value::Null] {
        let candidate = cfg_with("password", password.clone());
        assert_eq!(target_from_cfg(&candidate).unwrap().password, None, "{password}");
    }
    let without_password = target_from_cfg(&cfg_without("password")).unwrap();
    assert_eq!(without_password.password, None);
    assert_eq!(without_password.key_path, None);
    assert_eq!(target_from_cfg(&cfg_with("keyPath", json!(""))).unwrap().key_path, None);
}

#[test]
fn a_password_is_trimmed_and_nothing_else_is() {
    let target = target_from_cfg(&json!({
        "host": "nas.local", "port": 22, "username": "admin", "password": "  pass word \n"
    }))
    .unwrap();
    assert_eq!(target.password.as_deref(), Some("pass word"));
    assert_eq!(target.username, "admin");
}

// ---------------------------------------------------------------------------
// failure_code
// ---------------------------------------------------------------------------

#[test]
fn a_changed_host_key_is_recognised_by_the_message_the_connection_gives() {
    let message = host_key_changed_message("nas.local", "SHA256:pinned", "SHA256:presented");
    assert_eq!(failure_code(&message), Some(HOST_KEY_CHANGED));
    assert_eq!(HOST_KEY_CHANGED, "HOST_KEY_CHANGED");
}

#[test]
fn an_unreadable_key_file_is_recognised_by_its_message() {
    assert_eq!(failure_code("Cannot read key file: The system cannot find the file specified."), Some(KEY_READ_FAILED));
    assert_eq!(KEY_READ_FAILED, "KEY_READ_FAILED");
}

#[test]
fn ordinary_failures_have_no_code() {
    for message in [
        "All configured authentication methods failed",
        HANDSHAKE_TIMEOUT_MESSAGE,
        "connect ECONNREFUSED 10.0.0.1:22",
        "",
        "The host key was nice",
        "Please check: Cannot read key file: not at the start",
    ] {
        assert_eq!(failure_code(message), None, "{message}");
    }
}

// ---------------------------------------------------------------------------
// ssh:test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_working_connection_replies_ok_and_is_hung_up_at_once() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    let reply = test_connection(&connector, &cfg(), LONG_TIMEOUT).await;

    assert_eq!(reply, json!({ "ok": true }));
    assert_eq!((connector.connects(), connector.closes()), (1, 1));
    assert!(nas.calls().is_empty(), "the test must not read or write anything on the NAS: {:?}", nas.calls());
}

#[tokio::test]
async fn the_connection_is_made_with_the_candidate_the_renderer_sent() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);
    let candidate = json!({
        "host": "10.0.0.1", "port": 2222, "username": "backup", "password": " pw ", "keyPath": "~/.ssh/id_ed25519"
    });

    test_connection(&connector, &candidate, LONG_TIMEOUT).await;

    assert_eq!(
        connector.targets(),
        [SeenTarget {
            host: "10.0.0.1".into(),
            port: 2222,
            username: "backup".into(),
            password: Some("pw".into()),
            key_path: Some("~/.ssh/id_ed25519".into()),
        }]
    );
}

#[tokio::test]
async fn an_invalid_candidate_is_refused_before_anything_is_dialled() {
    let nas = FakeNas::new();
    let connector = FakeConnector::serving(&nas);

    assert_eq!(test_connection(&connector, &Value::Null, LONG_TIMEOUT).await, failure_reply(NOT_AN_OBJECT));
    assert_eq!(test_connection(&connector, &cfg_with("host", json!(" ")), LONG_TIMEOUT).await, failure_reply(BAD_HOST));
    assert_eq!(test_connection(&connector, &cfg_with("port", json!(0)), LONG_TIMEOUT).await, failure_reply(BAD_PORT));
    assert_eq!(
        test_connection(&connector, &cfg_without("username"), LONG_TIMEOUT).await,
        failure_reply(BAD_USERNAME)
    );
    assert_eq!((connector.connects(), connector.closes()), (0, 0));
}

#[tokio::test]
async fn a_failed_login_replies_with_the_message_and_no_code() {
    let connector = FakeConnector::failing("All configured authentication methods failed");

    let reply = test_connection(&connector, &cfg(), LONG_TIMEOUT).await;

    assert_eq!(reply, failure_reply("All configured authentication methods failed"));
    assert!(reply.get("code").is_none(), "{reply}");
    assert_eq!(connector.closes(), 0, "nothing was opened, so nothing is closed");
}

#[tokio::test]
async fn an_unreachable_host_replies_with_the_transports_message() {
    let connector = FakeConnector::refused("connect ECONNREFUSED 10.0.0.1:22");

    let reply = test_connection(&connector, &cfg_with("host", json!("10.0.0.1")), LONG_TIMEOUT).await;

    assert_eq!(reply["ok"], json!(false));
    assert_eq!(reply["error"], json!("connect ECONNREFUSED 10.0.0.1:22"));
}

#[tokio::test]
async fn a_changed_host_key_replies_with_its_message_and_the_changed_code() {
    let message = host_key_changed_message("nas.local", "SHA256:pinned", "SHA256:presented");
    let connector = FakeConnector::failing(&message);

    let reply = test_connection(&connector, &cfg(), LONG_TIMEOUT).await;

    assert_eq!(reply, json!({ "ok": false, "error": message, "code": "HOST_KEY_CHANGED" }));
}

#[tokio::test]
async fn an_unreadable_key_file_replies_with_its_message_and_the_key_code() {
    let connector = FakeConnector::failing("Cannot read key file: no such file");

    let reply = test_connection(&connector, &cfg_with("keyPath", json!("~/.ssh/missing")), LONG_TIMEOUT).await;

    assert_eq!(reply, json!({ "ok": false, "error": "Cannot read key file: no such file", "code": "KEY_READ_FAILED" }));
}

#[tokio::test]
async fn a_host_that_never_answers_times_out_with_the_handshake_message() {
    let connector = FakeConnector::hanging();
    let started = Instant::now();

    let reply = tokio::time::timeout(Duration::from_secs(20), test_connection(&connector, &cfg(), SHORT_TIMEOUT))
        .await
        .expect("the test connection must give up by itself");

    assert_eq!(reply, failure_reply(HANDSHAKE_TIMEOUT_MESSAGE));
    assert!(started.elapsed() >= SHORT_TIMEOUT, "gave up early: {:?}", started.elapsed());
}

// ---------------------------------------------------------------------------
// connect_within
// ---------------------------------------------------------------------------

#[test]
fn the_setup_connection_gets_ten_seconds_like_the_electron_build() {
    assert_eq!(SETUP_CONNECT_TIMEOUT, Duration::from_secs(10));
    assert_eq!(HANDSHAKE_TIMEOUT_MESSAGE, "Timed out while waiting for handshake");
}

#[tokio::test]
async fn connect_within_hands_back_the_session_of_a_connection_that_is_ready_in_time() {
    let nas = FakeNas::new();
    nas.file("/probe.txt", "x");
    let connector = FakeConnector::serving(&nas);
    let target = target_from_cfg(&cfg()).unwrap();

    let session = connect_within(&connector, &target, LONG_TIMEOUT).await.expect("connected");

    assert!(session.is_file("/probe.txt"), "it is the NAS the connector serves");
}

#[tokio::test]
async fn connect_within_fails_with_the_handshake_message_when_the_deadline_passes() {
    let connector = FakeConnector::hanging();
    let target = target_from_cfg(&cfg()).unwrap();

    let failure = match tokio::time::timeout(Duration::from_secs(20), connect_within(&connector, &target, SHORT_TIMEOUT))
        .await
        .expect("must not hang")
    {
        Ok(_) => panic!("a hanging connection cannot succeed"),
        Err(failure) => failure,
    };

    assert_eq!(failure.message, HANDSHAKE_TIMEOUT_MESSAGE);
    assert_eq!(failure.io_kind, None);
}

#[tokio::test]
async fn connect_within_passes_the_connectors_own_failure_through() {
    let connector = FakeConnector::refused("connect ECONNREFUSED 10.0.0.1:22");
    let target = target_from_cfg(&cfg()).unwrap();

    let failure = match connect_within(&connector, &target, LONG_TIMEOUT).await {
        Ok(_) => panic!("a refused connection cannot succeed"),
        Err(failure) => failure,
    };

    assert_eq!(failure.message, "connect ECONNREFUSED 10.0.0.1:22");
    assert_eq!(failure.io_kind, Some(std::io::ErrorKind::ConnectionRefused));
}
