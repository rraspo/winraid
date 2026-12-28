//! Pinned SSH host keys, stored in the config under `knownHostKeys` as
//! `{ "host:port": "SHA256:..." }`, the same store `electron/known-hosts.js`
//! uses. Pins are keyed by host and port, not by connection id: two
//! connection records pointing at one NAS share a pin.

use super::{Config, ConfigError};

/// The store key for a host: `"host:port"`, with a missing or zero port
/// meaning 22 (`hostKeyId` in `electron/known-hosts.js`).
pub fn host_key_id(host: &str, port: Option<u16>) -> String {
    let _ = (host, port);
    unimplemented!()
}

/// Fingerprints a raw host key the way OpenSSH prints one: `SHA256:` followed
/// by the unpadded standard base64 of the SHA-256 digest of the key bytes
/// (`hostKeyFingerprint` in `electron/ssh-connection.js`).
pub fn host_key_fingerprint(raw_key: &[u8]) -> String {
    let _ = raw_key;
    unimplemented!()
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
    /// The pinned fingerprint for `host:port`, if any.
    pub fn pinned_host_key(&self, host: &str, port: Option<u16>) -> Option<String> {
        let _ = (host, port);
        unimplemented!()
    }

    /// Pins `fingerprint` for `host:port` and saves, leaving every other pin
    /// as it was. Creates `knownHostKeys` when it does not exist yet.
    pub fn pin_host_key(&mut self, host: &str, port: Option<u16>, fingerprint: &str) -> Result<(), ConfigError> {
        let _ = (host, port, fingerprint);
        unimplemented!()
    }

    /// Drops the pin for `host:port` and saves. Forgetting a host that is not
    /// pinned is not an error.
    pub fn forget_host_key(&mut self, host: &str, port: Option<u16>) -> Result<(), ConfigError> {
        let _ = (host, port);
        unimplemented!()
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
        let _ = (host, port, raw_key, may_pin);
        unimplemented!()
    }
}
