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

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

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

impl SecretField {
    /// Both fields, in the order they appear in a connection record.
    pub(crate) const ALL: [SecretField; 2] = [SecretField::SftpPassword, SecretField::SmbPassword];

    /// The connection record key holding this field's `password`.
    pub(crate) fn section(self) -> &'static str {
        match self {
            SecretField::SftpPassword => "sftp",
            SecretField::SmbPassword => "smb",
        }
    }
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            SecretError::LocalStateUnreadable => "the Local State file is missing, unreadable or not JSON",
            SecretError::MissingKey => "the Local State file has no os_crypt.encrypted_key",
            SecretError::InvalidKeyFormat => "os_crypt.encrypted_key in Local State is malformed",
            SecretError::KeyUnwrapFailed => "Windows could not unwrap the saved-password key for this user",
            SecretError::KeyUnavailable => "no saved-password key is available",
            SecretError::InvalidEncoding => "a saved password is not valid base64",
            SecretError::Tampered => "a saved password failed authentication (altered, or made with another key)",
            SecretError::Undecryptable => "a saved password could not be decrypted",
            SecretError::EncryptFailed => "encrypting a password failed",
            SecretError::Unsupported => "saved-password encryption is only available on Windows",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SecretError {}

const ENC_PREFIX: &str = "enc:";
const DPAPI_PREFIX: &[u8] = b"DPAPI";
const V10_PREFIX: &[u8] = b"v10";
const KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;
const TAG_LENGTH: usize = 16;

/// The unwrapped OSCrypt key of one Electron profile.
#[derive(Clone)]
pub struct OsCrypt {
    // Wiped from memory when the last copy is dropped.
    key: Zeroizing<[u8; KEY_LENGTH]>,
}

impl std::fmt::Debug for OsCrypt {
    /// Must not print the key.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("OsCrypt { key: <redacted> }")
    }
}

impl OsCrypt {
    /// Reads `os_crypt.encrypted_key` from the Local State file at `path`,
    /// strips the `DPAPI` prefix and unwraps the key with
    /// `CryptUnprotectData`. Never writes Local State. On other platforms
    /// returns [`SecretError::Unsupported`].
    pub fn from_local_state(path: &Path) -> Result<OsCrypt, SecretError> {
        if !cfg!(windows) {
            return Err(SecretError::Unsupported);
        }
        let bytes = std::fs::read(path).map_err(|_| SecretError::LocalStateUnreadable)?;
        let local_state: Value = serde_json::from_slice(&bytes).map_err(|_| SecretError::LocalStateUnreadable)?;
        let encoded = match local_state.get("os_crypt").and_then(|os_crypt| os_crypt.get("encrypted_key")) {
            None | Some(Value::Null) => return Err(SecretError::MissingKey),
            Some(Value::String(encoded)) => encoded,
            Some(_) => return Err(SecretError::InvalidKeyFormat),
        };
        let wrapped = Zeroizing::new(BASE64.decode(encoded).map_err(|_| SecretError::InvalidKeyFormat)?);
        let blob = wrapped.strip_prefix(DPAPI_PREFIX).ok_or(SecretError::InvalidKeyFormat)?;
        let unwrapped = dpapi_unprotect(blob).ok_or(SecretError::KeyUnwrapFailed)?;
        if unwrapped.len() != KEY_LENGTH {
            return Err(SecretError::InvalidKeyFormat);
        }
        let mut key = Zeroizing::new([0u8; KEY_LENGTH]);
        key.copy_from_slice(&unwrapped);
        Ok(OsCrypt { key })
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(self.key.as_slice()))
    }

    /// `body` is everything after the `v10` prefix: nonce, ciphertext, tag.
    fn decrypt_v10(&self, body: &[u8]) -> Result<String, SecretError> {
        if body.len() < NONCE_LENGTH + TAG_LENGTH {
            return Err(SecretError::Tampered);
        }
        let (nonce, sealed) = body.split_at(NONCE_LENGTH);
        let plaintext = self.cipher().decrypt(Nonce::from_slice(nonce), sealed).map_err(|_| SecretError::Tampered)?;
        utf8_or_wipe(plaintext)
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
        let Some(encoded) = stored.strip_prefix(ENC_PREFIX) else {
            return Ok(stored.to_string());
        };
        let payload = Zeroizing::new(BASE64.decode(encoded).map_err(|_| SecretError::InvalidEncoding)?);
        match payload.strip_prefix(V10_PREFIX) {
            Some(body) => self.decrypt_v10(body),
            // Chromium hands any other payload to DPAPI directly.
            None => {
                let plaintext = dpapi_unprotect(&payload).ok_or(SecretError::Undecryptable)?;
                utf8_or_wipe(plaintext.to_vec())
            }
        }
    }

    /// Encrypts a secret for the file: `"enc:" + base64("v10" ‖ nonce ‖
    /// AES-256-GCM(ciphertext ‖ tag))` with a fresh random nonce per call, the
    /// format Electron `safeStorage.decryptString` reads. An empty string is
    /// returned as `""`, as `encryptValue` in `electron/config.js` does.
    pub fn encrypt_value(&self, plaintext: &str) -> Result<String, SecretError> {
        if plaintext.is_empty() {
            return Ok(String::new());
        }
        let mut nonce = [0u8; NONCE_LENGTH];
        OsRng.try_fill_bytes(&mut nonce).map_err(|_| SecretError::EncryptFailed)?;
        let sealed = self
            .cipher()
            .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
            .map_err(|_| SecretError::EncryptFailed)?;
        let mut payload = Vec::with_capacity(V10_PREFIX.len() + NONCE_LENGTH + sealed.len());
        payload.extend_from_slice(V10_PREFIX);
        payload.extend_from_slice(&nonce);
        payload.extend_from_slice(&sealed);
        Ok(format!("{ENC_PREFIX}{}", BASE64.encode(payload)))
    }
}

/// Takes ownership of decrypted bytes; when they are not UTF-8 they are wiped
/// before the error is returned.
fn utf8_or_wipe(bytes: Vec<u8>) -> Result<String, SecretError> {
    String::from_utf8(bytes).map_err(|error| {
        let mut bytes = error.into_bytes();
        bytes.zeroize();
        SecretError::Undecryptable
    })
}

/// `CryptUnprotectData` for the current user, with UI prompts forbidden.
/// `None` when DPAPI refuses the blob. The buffer DPAPI allocates is wiped
/// and released with `LocalFree`; the caller gets a self-wiping copy.
#[cfg(windows)]
fn dpapi_unprotect(blob: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

    if blob.is_empty() {
        return None;
    }
    let length = u32::try_from(blob.len()).ok()?;
    // DPAPI only reads the input; the cast to *mut is what the API type wants.
    let input = CRYPT_INTEGER_BLOB { cbData: length, pbData: blob.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at `blob`, which outlives the call; `output` is
    // a valid out-parameter that DPAPI fills with a LocalAlloc'd buffer.
    let result = unsafe { CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output) };
    if output.pbData.is_null() {
        return None;
    }
    // SAFETY: on return DPAPI owns `output.cbData` bytes at `output.pbData`,
    // which stay valid until the LocalFree below and are not used after it.
    let copy = unsafe {
        let buffer = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let copy = Zeroizing::new(buffer.to_vec());
        buffer.zeroize();
        let _ = LocalFree(Some(HLOCAL(output.pbData as _)));
        copy
    };
    result.ok().map(|_| copy)
}

#[cfg(not(windows))]
fn dpapi_unprotect(_blob: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    None
}
