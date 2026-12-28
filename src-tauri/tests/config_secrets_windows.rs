//! Acceptance tests for saved passwords in the Electron `safeStorage` format
//! (Chromium OSCrypt on Windows). Every test builds its own Local State in a
//! temp folder: a key wrapped with DPAPI for the current user and stored as
//! base64("DPAPI" + blob) under `os_crypt.encrypted_key`. Values are produced
//! and checked with an AES-256-GCM codec written here, independent of the
//! code under test. No real profile is ever read.
#![cfg(windows)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::json;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};
use winraid_lib::config::{Config, OsCrypt, SecretError, SecretField};

use common::*;

// ---------------------------------------------------------------------------
// Test-side OSCrypt: DPAPI wrap and an independent v10 codec
// ---------------------------------------------------------------------------

fn dpapi_protect(data: &[u8]) -> Vec<u8> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&input, PCWSTR::null(), None, None, None, 0, &mut output).expect("CryptProtectData");
        let protected = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData as _)));
        protected
    }
}

fn random_key() -> [u8; 32] {
    let key = Aes256Gcm::generate_key(OsRng);
    key.into()
}

/// Writes a Chromium-shaped Local State whose `os_crypt.encrypted_key` holds
/// `key` wrapped with DPAPI.
fn write_local_state(dir: &Path, key: &[u8]) -> PathBuf {
    let mut wrapped = b"DPAPI".to_vec();
    wrapped.extend(dpapi_protect(key));
    write_local_state_raw(dir, &BASE64.encode(wrapped))
}

fn write_local_state_raw(dir: &Path, encrypted_key: &str) -> PathBuf {
    let path = dir.join("Local State");
    let local_state = json!({
        "browser": { "enabled_labs_experiments": [] },
        "os_crypt": { "audit_enabled": true, "encrypted_key": encrypted_key },
        "user_experience_metrics": { "low_entropy_source3": 1234 }
    });
    fs::write(&path, serde_json::to_string(&local_state).unwrap()).unwrap();
    path
}

fn v10_payload(key: &[u8; 32], plaintext: &str) -> Vec<u8> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let sealed = cipher.encrypt(&nonce, plaintext.as_bytes()).expect("seal");
    let mut payload = b"v10".to_vec();
    payload.extend_from_slice(&nonce);
    payload.extend(sealed);
    payload
}

/// What Electron's safeStorage.encryptString writes, as WinRaid stores it.
fn v10_encrypt(key: &[u8; 32], plaintext: &str) -> String {
    format!("enc:{}", BASE64.encode(v10_payload(key, plaintext)))
}

/// What Electron's safeStorage.decryptString does with a v10 value.
fn v10_decrypt(key: &[u8; 32], stored: &str) -> String {
    let payload = BASE64.decode(stored.strip_prefix("enc:").expect("enc: prefix")).expect("base64");
    assert_eq!(&payload[..3], b"v10", "must use the v10 OSCrypt prefix");
    assert!(payload.len() >= 3 + 12 + 16, "nonce and tag present");
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&payload[3..15]), &payload[15..])
        .expect("decrypts with the Local State key");
    String::from_utf8(plaintext).expect("utf-8")
}

fn crypto_for(dir: &Path, key: &[u8; 32]) -> OsCrypt {
    OsCrypt::from_local_state(&write_local_state(dir, key)).expect("Local State key unwraps")
}

/// A fixture copy plus an OsCrypt for the key its passwords were made with.
fn fixture_with_key() -> (tempfile::TempDir, PathBuf, OsCrypt) {
    let (dir, path) = fixture_copy();
    let crypto = crypto_for(dir.path(), &FIXTURE_KEY);
    (dir, path, crypto)
}

// ---------------------------------------------------------------------------
// Local State
// ---------------------------------------------------------------------------

#[test]
fn the_local_state_key_decrypts_a_safe_storage_value() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let stored = v10_encrypt(&key, "hunter2");
    assert_eq!(crypto.decrypt_value(&stored).unwrap(), "hunter2");
}

#[test]
fn reading_local_state_never_modifies_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_local_state(dir.path(), &random_key());
    let before = fs::read(&path).unwrap();
    OsCrypt::from_local_state(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn a_missing_local_state_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = OsCrypt::from_local_state(&dir.path().join("Local State"));
    assert_eq!(result.err(), Some(SecretError::LocalStateUnreadable));
}

#[test]
fn a_local_state_that_is_not_json_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Local State");
    fs::write(&path, "not json").unwrap();
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::LocalStateUnreadable));
}

#[test]
fn a_local_state_without_a_key_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Local State");
    fs::write(&path, r#"{ "os_crypt": { "audit_enabled": true } }"#).unwrap();
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::MissingKey));
}

#[test]
fn a_key_without_the_dpapi_prefix_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_local_state_raw(dir.path(), &BASE64.encode(dpapi_protect(&random_key())));
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::InvalidKeyFormat));
}

#[test]
fn a_key_that_is_not_base64_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_local_state_raw(dir.path(), "%%% not base64 %%%");
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::InvalidKeyFormat));
}

#[test]
fn a_key_dpapi_cannot_unwrap_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut wrapped = b"DPAPI".to_vec();
    wrapped.extend_from_slice(&[0x5a; 64]);
    let path = write_local_state_raw(dir.path(), &BASE64.encode(wrapped));
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::KeyUnwrapFailed));
}

#[test]
fn a_key_of_the_wrong_length_is_a_typed_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_local_state(dir.path(), &[7u8; 16]);
    assert_eq!(OsCrypt::from_local_state(&path).err(), Some(SecretError::InvalidKeyFormat));
}

// ---------------------------------------------------------------------------
// decrypt_value
// ---------------------------------------------------------------------------

#[test]
fn plaintext_values_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    assert_eq!(crypto.decrypt_value("plain-fallback").unwrap(), "plain-fallback");
    assert_eq!(crypto.decrypt_value("").unwrap(), "");
    assert_eq!(crypto.decrypt_value("ENC:not-the-prefix").unwrap(), "ENC:not-the-prefix");
}

#[test]
fn unicode_secrets_survive() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);
    let secret = "contraseña-ñandú-🔑";
    assert_eq!(crypto.decrypt_value(&v10_encrypt(&key, secret)).unwrap(), secret);
}

#[test]
fn altered_ciphertext_is_reported_as_tampered() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let mut payload = v10_payload(&key, "hunter2");
    payload[3 + 12] ^= 0x01; // first ciphertext byte
    let stored = format!("enc:{}", BASE64.encode(&payload));
    assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Tampered));
}

#[test]
fn an_altered_tag_is_reported_as_tampered() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let mut payload = v10_payload(&key, "hunter2");
    let last = payload.len() - 1;
    payload[last] ^= 0x80;
    let stored = format!("enc:{}", BASE64.encode(&payload));
    assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Tampered));
}

#[test]
fn an_altered_nonce_is_reported_as_tampered() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let mut payload = v10_payload(&key, "hunter2");
    payload[3] ^= 0xff;
    let stored = format!("enc:{}", BASE64.encode(&payload));
    assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Tampered));
}

#[test]
fn a_value_made_with_another_key_is_reported_as_tampered() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    let stored = v10_encrypt(&random_key(), "hunter2");
    assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Tampered));
}

#[test]
fn a_truncated_v10_value_is_reported_as_tampered_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);
    let payload = v10_payload(&key, "hunter2");

    for length in [3, 10, 15, 3 + 12 + 15] {
        let stored = format!("enc:{}", BASE64.encode(&payload[..length]));
        assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Tampered), "length {length}");
    }
}

#[test]
fn a_value_with_an_unknown_prefix_is_undecryptable() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let mut payload = v10_payload(&key, "hunter2");
    payload[..3].copy_from_slice(b"v11");
    let stored = format!("enc:{}", BASE64.encode(&payload));
    assert_eq!(crypto.decrypt_value(&stored), Err(SecretError::Undecryptable));

    assert_eq!(crypto.decrypt_value("enc:"), Err(SecretError::Undecryptable));
}

#[test]
fn an_enc_value_that_is_not_base64_is_an_encoding_error() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    assert_eq!(crypto.decrypt_value("enc:%%%not base64%%%"), Err(SecretError::InvalidEncoding));
}

#[test]
fn a_raw_dpapi_value_decrypts_as_chromium_falls_back_to_dpapi() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    let stored = format!("enc:{}", BASE64.encode(dpapi_protect(b"legacy-secret")));
    assert_eq!(crypto.decrypt_value(&stored).unwrap(), "legacy-secret");
}

#[test]
fn errors_and_debug_output_never_show_secrets_or_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let mut payload = v10_payload(&key, "hunter2");
    payload[3 + 12] ^= 0x01;
    let encoded = BASE64.encode(&payload);
    let error = crypto.decrypt_value(&format!("enc:{encoded}")).unwrap_err();

    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains("hunter2"));
        assert!(!text.contains(&encoded));
    }

    let debug = format!("{crypto:?}");
    assert!(!debug.contains(&BASE64.encode(key)), "Debug leaked the key: {debug}");
    assert!(!debug.contains(&format!("{key:?}")), "Debug leaked the key: {debug}");
    let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(!debug.to_lowercase().contains(&hex), "Debug leaked the key: {debug}");
}

// ---------------------------------------------------------------------------
// encrypt_value
// ---------------------------------------------------------------------------

#[test]
fn encrypt_then_decrypt_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    let stored = crypto.encrypt_value("hunter2").unwrap();
    assert!(stored.starts_with("enc:"));
    assert!(!stored.contains("hunter2"));
    assert_eq!(crypto.decrypt_value(&stored).unwrap(), "hunter2");
}

#[test]
fn encrypted_values_are_the_format_electron_reads() {
    let dir = tempfile::tempdir().unwrap();
    let key = random_key();
    let crypto = crypto_for(dir.path(), &key);

    let stored = crypto.encrypt_value("hunter2").unwrap();

    assert_eq!(v10_decrypt(&key, &stored), "hunter2");
    let payload = BASE64.decode(&stored[4..]).unwrap();
    assert_eq!(payload.len(), 3 + 12 + "hunter2".len() + 16, "v10 + nonce + ciphertext + tag, nothing else");
}

#[test]
fn every_encryption_uses_a_fresh_nonce() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    let first = crypto.encrypt_value("hunter2").unwrap();
    let second = crypto.encrypt_value("hunter2").unwrap();
    assert_ne!(first, second);
    assert_ne!(BASE64.decode(&first[4..]).unwrap()[3..15], BASE64.decode(&second[4..]).unwrap()[3..15]);
}

#[test]
fn an_empty_secret_is_stored_empty() {
    let dir = tempfile::tempdir().unwrap();
    let crypto = crypto_for(dir.path(), &random_key());
    assert_eq!(crypto.encrypt_value("").unwrap(), "");
}

// ---------------------------------------------------------------------------
// The config store with a key
// ---------------------------------------------------------------------------

#[test]
fn the_fixture_passwords_decrypt_on_load() {
    let fixture = fixture_value();
    // The fixture itself is checked with the test's own codec first.
    assert_eq!(
        v10_decrypt(&FIXTURE_KEY, fixture["connections"][0]["sftp"]["password"].as_str().unwrap()),
        FIXTURE_SFTP_PASSWORD
    );
    assert_eq!(
        v10_decrypt(&FIXTURE_KEY, fixture["connections"][1]["smb"]["password"].as_str().unwrap()),
        FIXTURE_SMB_PASSWORD
    );

    let (_dir, path, crypto) = fixture_with_key();
    let config = Config::load(&path, Some(crypto)).unwrap();

    let connections = config.get("connections").unwrap();
    assert_eq!(connections[0]["sftp"]["password"], json!(FIXTURE_SFTP_PASSWORD));
    assert_eq!(connections[1]["smb"]["password"], json!(FIXTURE_SMB_PASSWORD));
    assert_eq!(connections[2]["sftp"]["password"], json!("plain-fallback"));
    assert_eq!(connections[0]["smb"]["password"], json!(""));
    assert!(config.secret_issues().is_empty(), "got {:?}", config.secret_issues());
}

#[test]
fn a_tampered_password_in_the_file_is_reported_and_never_lost() {
    let (dir, path) = fixture_copy();
    let mut raw = fixture_value();
    let original = raw["connections"][0]["sftp"]["password"].as_str().unwrap().to_string();
    let mut payload = BASE64.decode(&original[4..]).unwrap();
    payload[20] ^= 0x01;
    let tampered = format!("enc:{}", BASE64.encode(&payload));
    raw["connections"][0]["sftp"]["password"] = json!(tampered);
    fs::write(&path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

    let crypto = crypto_for(dir.path(), &FIXTURE_KEY);
    let mut config = Config::load(&path, Some(crypto)).expect("a bad secret never fails the load");

    let issues = config.secret_issues();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].connection_id, "conn-sftp-1");
    assert_eq!(issues[0].field, SecretField::SftpPassword);
    assert_eq!(issues[0].error, SecretError::Tampered);

    let connections = config.get("connections").unwrap();
    assert_eq!(connections[0]["sftp"]["password"], json!(""));
    assert_eq!(connections[1]["smb"]["password"], json!(FIXTURE_SMB_PASSWORD), "other secrets still decrypt");

    // Writing the connections back as read keeps the tampered value as it was.
    config.set_from_renderer("connections", connections).unwrap();
    assert_eq!(read_json(&path)["connections"][0]["sftp"]["password"], json!(tampered));
}

#[test]
fn a_new_password_is_saved_in_the_format_electron_reads() {
    let (_dir, path, crypto) = fixture_with_key();
    let mut config = Config::load(&path, Some(crypto)).unwrap();

    let mut connections = config.get("connections").unwrap();
    connections[2]["sftp"]["password"] = json!("brand-new-secret");
    let outcome = config.set_from_renderer("connections", connections).unwrap();

    assert!(!outcome.encryption_warning);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("brand-new-secret"), "the plaintext must never reach the file");
    let stored = read_json(&path)["connections"][2]["sftp"]["password"].as_str().unwrap().to_string();
    assert_eq!(v10_decrypt(&FIXTURE_KEY, &stored), "brand-new-secret");

    let reloaded = Config::load(&path, Some(crypto_for(path.parent().unwrap(), &FIXTURE_KEY))).unwrap();
    assert_eq!(reloaded.get("connections").unwrap()[2]["sftp"]["password"], json!("brand-new-secret"));
}

#[test]
fn a_changed_encrypted_password_is_re_encrypted() {
    let (_dir, path, crypto) = fixture_with_key();
    let mut config = Config::load(&path, Some(crypto)).unwrap();

    let mut connections = config.get("connections").unwrap();
    connections[1]["smb"]["password"] = json!("rotated-smb");
    config.set_from_renderer("connections", connections).unwrap();

    let stored = read_json(&path)["connections"][1]["smb"]["password"].as_str().unwrap().to_string();
    assert_ne!(json!(stored), fixture_value()["connections"][1]["smb"]["password"]);
    assert_eq!(v10_decrypt(&FIXTURE_KEY, &stored), "rotated-smb");
}

#[test]
fn unchanged_passwords_are_written_back_byte_for_byte() {
    let (_dir, path, crypto) = fixture_with_key();
    let mut config = Config::load(&path, Some(crypto)).unwrap();

    let connections = config.get("connections").unwrap();
    config.set_from_renderer("connections", connections).unwrap();
    config.set_from_renderer("browse.cacheMode", json!("none")).unwrap();

    let saved = read_json(&path);
    let fixture = fixture_value();
    assert_eq!(saved["connections"], fixture["connections"], "no re-encryption of untouched secrets");
}

#[test]
fn a_plaintext_password_is_encrypted_once_it_changes() {
    let (_dir, path, crypto) = fixture_with_key();
    let mut config = Config::load(&path, Some(crypto)).unwrap();

    let mut connections = config.get("connections").unwrap();
    connections[2]["sftp"]["password"] = json!("now-protected");
    config.set_from_renderer("connections", connections).unwrap();

    let stored = read_json(&path)["connections"][2]["sftp"]["password"].as_str().unwrap().to_string();
    assert!(stored.starts_with("enc:"));
    assert_eq!(v10_decrypt(&FIXTURE_KEY, &stored), "now-protected");
}
