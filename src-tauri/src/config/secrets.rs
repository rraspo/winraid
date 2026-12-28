//! Saved passwords in the format Electron `safeStorage` writes on Windows.
//!
//! Electron's synchronous `safeStorage.encryptString` is Chromium OSCrypt:
//!
//! - The profile's `Local State` JSON holds `os_crypt.encrypted_key`, which is
//!   base64 of the ASCII bytes `DPAPI` followed by a DPAPI-protected (current
//!   user scope) 32-byte AES-256 key.
//! - An encrypted string is the bytes `v10`, a 12-byte random nonce, then the
//!   AES-256-GCM ciphertext with its 16-byte tag appended (no associated
//!   data).
//! - A payload that does not start with `v10` is handed to DPAPI directly
//!   (`CryptUnprotectData`), which is how Chromium reads values written before
//!   the Local State key existed.
//!
//! WinRaid stores `"enc:" + base64(payload)` in `config.json`.
//!
//! New secrets are written in that same `v10` format with the same Local
//! State key, so the Electron build keeps reading every password this build
//! saves for as long as both builds share the file.

use std::path::Path;

/// Which saved password of a connection record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretField {
    /// `connections[].sftp.password`
    SftpPassword,
    /// `connections[].smb.password`
    SmbPassword,
}

/// A saved password that could not be decrypted when the config was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretIssue {
    /// The `id` of the connection record holding the value.
    pub connection_id: String,
    pub field: SecretField,
    pub error: SecretError,
}

/// Why a secret could not be read or written. No variant carries the secret,
/// the ciphertext or the key, and neither `Display` nor `Debug` prints them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The Local State file is missing or unreadable, or is not JSON.
    LocalStateUnreadable,
    /// Local State has no `os_crypt.encrypted_key`.
    MissingKey,
    /// `os_crypt.encrypted_key` is not base64, lacks the `DPAPI` prefix, or
    /// unwraps to something other than 32 bytes.
    InvalidKeyFormat,
    /// DPAPI refused to unwrap the Local State key (another user or machine,
    /// or a password reset by an administrator).
    KeyUnwrapFailed,
    /// No key is available: the config was opened without an [`OsCrypt`].
    KeyUnavailable,
    /// The text after `enc:` is not valid base64.
    InvalidEncoding,
    /// A `v10` value failed authentication: altered ciphertext or tag, a
    /// different key, or too short to hold a nonce and tag.
    Tampered,
    /// A value without the `v10` prefix that DPAPI could not decrypt either.
    Undecryptable,
    /// Encryption failed.
    EncryptFailed,
    /// DPAPI is only available on Windows.
    Unsupported,
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _ = formatter;
        unimplemented!()
    }
}

impl std::error::Error for SecretError {}

/// The unwrapped OSCrypt key of one Electron profile.
#[derive(Clone)]
pub struct OsCrypt {
    _private: (),
}

impl std::fmt::Debug for OsCrypt {
    /// Must not print the key.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _ = formatter;
        unimplemented!()
    }
}

impl OsCrypt {
    /// Reads `os_crypt.encrypted_key` from the Local State file at `path`,
    /// strips the `DPAPI` prefix and unwraps the key with
    /// `CryptUnprotectData`. Never writes Local State. On other platforms
    /// returns [`SecretError::Unsupported`].
    pub fn from_local_state(path: &Path) -> Result<OsCrypt, SecretError> {
        let _ = path;
        unimplemented!()
    }

    /// Reads one stored value.
    ///
    /// - Not a string starting with `enc:`: returned as-is (plaintext passes
    ///   through).
    /// - `enc:` + base64 of `v10`‖nonce‖ciphertext‖tag: AES-256-GCM decrypted.
    /// - `enc:` + base64 of anything else: DPAPI-decrypted, as Chromium does.
    ///
    /// Errors: [`SecretError::InvalidEncoding`], [`SecretError::Tampered`],
    /// [`SecretError::Undecryptable`]. Never panics on any input.
    pub fn decrypt_value(&self, stored: &str) -> Result<String, SecretError> {
        let _ = stored;
        unimplemented!()
    }

    /// Encrypts a secret for the file: `"enc:" + base64("v10" ‖ nonce ‖
    /// AES-256-GCM(ciphertext ‖ tag))` with a fresh random nonce per call, the
    /// format Electron `safeStorage.decryptString` reads. An empty string is
    /// returned as `""`, as `encryptValue` in `electron/config.js` does.
    pub fn encrypt_value(&self, plaintext: &str) -> Result<String, SecretError> {
        let _ = plaintext;
        unimplemented!()
    }
}
