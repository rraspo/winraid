//! Pinned SSH host keys, stored in the config under `knownHostKeys` as
//! `{ "host:port": "SHA256:..." }`, the same store `electron/known-hosts.js`
//! uses. Pins are keyed by host and port, not by connection id: two
//! connection records pointing at one NAS share a pin.

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{Config, ConfigError};

const STORE_KEY: &str = "knownHostKeys";

/// The store key for a host: `"host:port"`, with a missing or zero port
/// meaning 22 (`hostKeyId` in `electron/known-hosts.js`).
pub fn host_key_id(host: &str, port: Option<u16>) -> String {
    let port = match port {
        Some(0) | None => 22,
        Some(port) => port,
    };
    format!("{host}:{port}")
}

/// Fingerprints a raw host key the way OpenSSH prints one: `SHA256:` followed
/// by the unpadded standard base64 of the SHA-256 digest of the key bytes
/// (`hostKeyFingerprint` in `electron/ssh-connection.js`).
pub fn host_key_fingerprint(raw_key: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(raw_key)))
}

/// The outcome of checking a presented host key against the pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyVerdict {
    /// The presented key matches the pin.
    Trusted,
    /// Nothing was pinned; the key was trusted and its fingerprint pinned and
    /// saved.
    PinnedOnFirstUse { fingerprint: String },
    /// Nothing was pinned and pinning was not allowed; trusted without
    /// recording anything.
    TrustedUnpinned { fingerprint: String },
    /// The presented key differs from the pin. The connection must be refused
    /// and the pin is left as it was.
    Changed { pinned: String, presented: String },
}

impl Config {
    /// The current pins as an owned map. A store that is missing or not an
    /// object reads as empty, as `getConfig('knownHostKeys') ?? {}` does.
    fn host_key_pins(&self) -> Map<String, Value> {
        match self.view_value(STORE_KEY) {
            Some(Value::Object(pins)) => pins.clone(),
            _ => Map::new(),
        }
    }

    /// The pinned fingerprint for `host:port`, if any.
    pub fn pinned_host_key(&self, host: &str, port: Option<u16>) -> Option<String> {
        match self.view_value(STORE_KEY) {
            // An empty pin counts as no pin, as the `!pinned` check in
            // `createSshConnection` treats it.
            Some(Value::Object(pins)) => pins
                .get(&host_key_id(host, port))
                .and_then(Value::as_str)
                .filter(|pin| !pin.is_empty())
                .map(str::to_string),
            _ => None,
        }
    }

    /// Pins `fingerprint` for `host:port` and saves, leaving every other pin
    /// as it was. Creates `knownHostKeys` when it does not exist yet.
    pub fn pin_host_key(&mut self, host: &str, port: Option<u16>, fingerprint: &str) -> Result<(), ConfigError> {
        let mut pins = self.host_key_pins();
        pins.insert(host_key_id(host, port), Value::String(fingerprint.to_string()));
        self.set(STORE_KEY, Value::Object(pins)).map(|_| ())
    }

    /// Drops the pin for `host:port` and saves. Forgetting a host that is not
    /// pinned is not an error.
    pub fn forget_host_key(&mut self, host: &str, port: Option<u16>) -> Result<(), ConfigError> {
        let mut pins = self.host_key_pins();
        pins.shift_remove(&host_key_id(host, port));
        self.set(STORE_KEY, Value::Object(pins)).map(|_| ())
    }

    /// Trust-on-first-use check of a presented raw host key, the rule
    /// `createSshConnection` in `electron/ssh-connection.js` applies:
    /// matching pin is trusted; no pin is trusted and pinned when `may_pin`
    /// (saved), or trusted without recording when not; a different key is
    /// [`HostKeyVerdict::Changed`] and never overwrites the pin.
    pub fn verify_host_key(
        &mut self,
        host: &str,
        port: Option<u16>,
        raw_key: &[u8],
        may_pin: bool,
    ) -> Result<HostKeyVerdict, ConfigError> {
        let presented = host_key_fingerprint(raw_key);
        match self.pinned_host_key(host, port) {
            Some(pinned) if pinned == presented => Ok(HostKeyVerdict::Trusted),
            Some(pinned) => Ok(HostKeyVerdict::Changed { pinned, presented }),
            None if may_pin => {
                self.pin_host_key(host, port, &presented)?;
                Ok(HostKeyVerdict::PinnedOnFirstUse { fingerprint: presented })
            }
            None => Ok(HostKeyVerdict::TrustedUnpinned { fingerprint: presented }),
        }
    }
}
