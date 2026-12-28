//! Acceptance tests for pinned SSH host keys: the store under
//! `knownHostKeys`, the fingerprint format and the trust-on-first-use check,
//! mirroring `electron/known-hosts.test.js` and the host key cases of
//! `electron/ssh-connection.test.js`.

mod common;

use serde_json::json;
use winraid_lib::config::{host_key_fingerprint, host_key_id, Config, HostKeyVerdict};

use common::*;

const HOST_KEY: &[u8] = b"ssh-ed25519 AAAA-the-real-nas";
const OTHER_KEY: &[u8] = b"ssh-ed25519 AAAA-an-impostor";
// Computed independently with Node's crypto exactly as hostKeyFingerprint
// in electron/ssh-connection.js does.
const HOST_KEY_FINGERPRINT: &str = "SHA256:FyfjKwugwbmQ8WmytU1YW8yVG19Xc4EbZEGm0llvwvA";
const OTHER_KEY_FINGERPRINT: &str = "SHA256:3A9O3fJSEoM2+I+2jzane0Q04dj9yXmSHQvGyz+21Yw";

fn empty_config() -> (tempfile::TempDir, std::path::PathBuf, Config) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let config = Config::load(&path, None).unwrap();
    (dir, path, config)
}

#[test]
fn a_pin_is_keyed_by_host_and_port() {
    assert_eq!(host_key_id("nas.local", Some(2222)), "nas.local:2222");
}

#[test]
fn a_missing_or_zero_port_means_22() {
    assert_eq!(host_key_id("nas.local", None), "nas.local:22");
    assert_eq!(host_key_id("nas.local", Some(0)), "nas.local:22");
    assert_eq!(host_key_id("10.0.0.1", Some(22)), "10.0.0.1:22");
}

#[test]
fn fingerprints_match_the_electron_build_byte_for_byte() {
    assert_eq!(host_key_fingerprint(HOST_KEY), HOST_KEY_FINGERPRINT);
    assert_eq!(host_key_fingerprint(OTHER_KEY), OTHER_KEY_FINGERPRINT);
}

#[test]
fn fingerprints_are_openssh_style_unpadded_base64() {
    let fingerprint = host_key_fingerprint(HOST_KEY);
    let body = fingerprint.strip_prefix("SHA256:").expect("SHA256: prefix");
    assert!(!body.is_empty());
    assert!(body.chars().all(|character| character.is_ascii_alphanumeric() || character == '+' || character == '/'));
    assert!(!fingerprint.ends_with('='));
    assert_eq!(host_key_fingerprint(HOST_KEY), fingerprint, "stable");
    assert_ne!(host_key_fingerprint(OTHER_KEY), fingerprint);
}

#[test]
fn reads_the_pins_the_electron_build_saved() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();
    assert_eq!(config.pinned_host_key("nas.local", Some(22)).as_deref(), Some(HOST_KEY_FINGERPRINT));
    assert_eq!(config.pinned_host_key("nas.local", None).as_deref(), Some(HOST_KEY_FINGERPRINT));
    assert_eq!(config.pinned_host_key("10.0.0.1", Some(2222)).as_deref(), Some(OTHER_KEY_FINGERPRINT));
}

#[test]
fn reads_nothing_for_a_host_never_seen() {
    let (_dir, path) = fixture_copy();
    let config = Config::load(&path, None).unwrap();
    assert_eq!(config.pinned_host_key("nas.local", Some(2222)), None);
    assert_eq!(config.pinned_host_key("other.local", None), None);

    let (_empty_dir, _empty_path, empty) = empty_config();
    assert_eq!(empty.pinned_host_key("nas.local", None), None);
}

#[test]
fn pinning_saves_without_disturbing_the_other_hosts() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    config.pin_host_key("backup.local", Some(22), "SHA256:abc").unwrap();

    assert_eq!(
        read_json(&path)["knownHostKeys"],
        json!({
            "nas.local:22": HOST_KEY_FINGERPRINT,
            "10.0.0.1:2222": OTHER_KEY_FINGERPRINT,
            "backup.local:22": "SHA256:abc"
        })
    );
    let mut expected = fixture_value();
    expected["knownHostKeys"]["backup.local:22"] = json!("SHA256:abc");
    assert_eq!(read_json(&path), expected, "nothing else in the file changes");
}

#[test]
fn pinning_creates_the_store_when_it_does_not_exist_yet() {
    let (_dir, path, mut config) = empty_config();
    config.pin_host_key("nas.local", None, "SHA256:abc").unwrap();
    assert_eq!(read_json(&path)["knownHostKeys"], json!({ "nas.local:22": "SHA256:abc" }));
    assert_eq!(config.pinned_host_key("nas.local", Some(22)).as_deref(), Some("SHA256:abc"));
}

#[test]
fn forgetting_drops_one_host_and_keeps_the_rest() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.forget_host_key("nas.local", None).unwrap();
    assert_eq!(read_json(&path)["knownHostKeys"], json!({ "10.0.0.1:2222": OTHER_KEY_FINGERPRINT }));
    assert_eq!(config.pinned_host_key("nas.local", None), None);
}

#[test]
fn forgetting_an_unpinned_host_is_not_an_error() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    config.forget_host_key("never.local", Some(22)).expect("no-op");
    assert_eq!(read_json(&path)["knownHostKeys"], fixture_value()["knownHostKeys"]);
}

#[test]
fn the_pinned_key_is_trusted_and_not_re_pinned() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();

    let verdict = config.verify_host_key("nas.local", Some(22), HOST_KEY, true).unwrap();

    assert_eq!(verdict, HostKeyVerdict::Trusted);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "a trusted key writes nothing");
}

#[test]
fn an_unknown_host_is_pinned_on_first_use_and_saved() {
    let (_dir, path, mut config) = empty_config();

    let verdict = config.verify_host_key("nas.local", Some(22), HOST_KEY, true).unwrap();

    assert_eq!(verdict, HostKeyVerdict::PinnedOnFirstUse { fingerprint: HOST_KEY_FINGERPRINT.to_string() });
    assert_eq!(read_json(&path)["knownHostKeys"], json!({ "nas.local:22": HOST_KEY_FINGERPRINT }));

    let reloaded = Config::load(&path, None).unwrap();
    assert_eq!(reloaded.pinned_host_key("nas.local", Some(22)).as_deref(), Some(HOST_KEY_FINGERPRINT));
}

#[test]
fn a_changed_key_is_refused_and_never_overwrites_the_pin() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();

    let verdict = config.verify_host_key("nas.local", Some(22), OTHER_KEY, true).unwrap();

    assert_eq!(
        verdict,
        HostKeyVerdict::Changed {
            pinned: HOST_KEY_FINGERPRINT.to_string(),
            presented: OTHER_KEY_FINGERPRINT.to_string(),
        }
    );
    assert_eq!(config.pinned_host_key("nas.local", Some(22)).as_deref(), Some(HOST_KEY_FINGERPRINT));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn each_port_is_its_own_trust_decision() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();

    // nas.local:22 is pinned to HOST_KEY; port 2222 on the same host is not.
    let verdict = config.verify_host_key("nas.local", Some(2222), OTHER_KEY, true).unwrap();

    assert_eq!(verdict, HostKeyVerdict::PinnedOnFirstUse { fingerprint: OTHER_KEY_FINGERPRINT.to_string() });
    assert_eq!(read_json(&path)["knownHostKeys"]["nas.local:2222"], json!(OTHER_KEY_FINGERPRINT));
    assert_eq!(read_json(&path)["knownHostKeys"]["nas.local:22"], json!(HOST_KEY_FINGERPRINT));
}

#[test]
fn a_missing_port_is_checked_as_22() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    assert_eq!(config.verify_host_key("nas.local", None, HOST_KEY, true).unwrap(), HostKeyVerdict::Trusted);
    assert!(matches!(
        config.verify_host_key("nas.local", None, OTHER_KEY, true).unwrap(),
        HostKeyVerdict::Changed { .. }
    ));
}

#[test]
fn with_pinning_off_an_unknown_host_is_trusted_without_recording_it() {
    let (_dir, path, mut config) = empty_config();

    let verdict = config.verify_host_key("nas.local", None, HOST_KEY, false).unwrap();

    assert_eq!(verdict, HostKeyVerdict::TrustedUnpinned { fingerprint: HOST_KEY_FINGERPRINT.to_string() });
    assert_eq!(config.pinned_host_key("nas.local", None), None);
    assert!(!path.exists(), "nothing may be written when pinning is off");
}

#[test]
fn with_pinning_off_a_key_contradicting_the_pin_is_still_refused() {
    let (_dir, path) = fixture_copy();
    let mut config = Config::load(&path, None).unwrap();
    let verdict = config.verify_host_key("nas.local", None, OTHER_KEY, false).unwrap();
    assert!(matches!(verdict, HostKeyVerdict::Changed { .. }));
}
