#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The key the encrypted passwords in `fixtures/config-3.2.0.json` were made
/// with: the bytes 0x00 to 0x1f. Test-only; never a real profile key.
pub const FIXTURE_KEY: [u8; 32] = {
    let mut key = [0u8; 32];
    let mut index = 0;
    while index < 32 {
        key[index] = index as u8;
        index += 1;
    }
    key
};

/// Plaintext of `connections[0].sftp.password` in the fixture.
pub const FIXTURE_SFTP_PASSWORD: &str = "correct horse battery staple";
/// Plaintext of `connections[1].smb.password` in the fixture.
pub const FIXTURE_SMB_PASSWORD: &str = "smb-secret-2";

pub fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("config-3.2.0.json")
}

pub fn fixture_text() -> String {
    fs::read_to_string(fixture_path()).expect("fixture readable")
}

pub fn fixture_value() -> Value {
    serde_json::from_str(&fixture_text()).expect("fixture is valid JSON")
}

/// A fresh temp dir holding a copy of the fixture as `config.json`.
pub fn fixture_copy() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("config.json");
    fs::write(&path, fixture_text()).expect("copy fixture");
    (dir, path)
}

/// A fresh temp dir holding `config.json` with the given content.
pub fn config_with(content: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("config.json");
    fs::write(&path, content).expect("write config");
    (dir, path)
}

pub fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("config readable")).expect("config is valid JSON")
}
