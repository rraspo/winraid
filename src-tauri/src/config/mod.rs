//! The WinRaid config store, read and written in the exact shape the Electron
//! build uses, so both builds can open the same `config.json` while the
//! Electron build is still shipping.
//!
//! Contract shared by every function in this module:
//!
//! - The file is plain JSON. Keys this build does not know (top level or
//!   nested, including unknown fields inside a connection record) are kept
//!   and written back untouched, in their original order.
//! - Writes are atomic: the new content goes to a temporary file in the same
//!   directory, which is then renamed over `config.json`. A failed save leaves
//!   the previous file as it was and no temporary file behind.
//! - Loading never writes the file.
//! - Saved passwords (`connections[].sftp.password` and
//!   `connections[].smb.password`) are handled by [`secrets`]: the in-memory
//!   view holds plaintext, the file holds the `enc:` form. A secret is never
//!   logged and never appears in an error message.

pub mod known_hosts;
pub mod secrets;
pub mod validation;

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};
use zeroize::Zeroize;

pub use known_hosts::{host_key_fingerprint, host_key_id, HostKeyVerdict};
pub use secrets::{OsCrypt, SecretError, SecretField, SecretIssue};
pub use validation::validate_remote_path;

/// Top-level keys the renderer may write through `config:set`. A write to
/// any other key (for example `knownHostKeys` or `stoppedWatchers`, which
/// only the backend owns) is refused by [`Config::set_from_renderer`].
///
/// Identical, entry for entry, to `CONFIG_SET_ALLOWLIST` in
/// `src/platform/configAllowlist.js`.
pub const CONFIG_SET_ALLOWLIST: &[&str] = &[
    "localFolder",
    "operation",
    "folderMode",
    "extensions",
    "ignoredExtensions",
    "backup",
    "connections",
    "backupByConnection",
    "browse",
    "playDefaults",
    "playWall",
    "snapshot",
    "thumbSeek",
    "activeConnectionId",
    "favoritesByConnection",
    "appearance",
    "defaultConnection",
    "trashByConnection",
];

/// The defaults a fresh install starts from, equal to `DEFAULTS` in
/// `electron/config.js`:
///
/// ```json
/// {
///   "backup": { "sources": [], "localDest": "" },
///   "browse": { "cacheMode": "stale", "cacheMutation": "update" },
///   "connections": [],
///   "snapshot": { "format": "jpeg" },
///   "activeConnectionId": null,
///   "defaultConnection": null,
///   "stoppedWatchers": []
/// }
/// ```
pub fn defaults() -> Value {
    json!({
        "backup": { "sources": [], "localDest": "" },
        "browse": { "cacheMode": "stale", "cacheMutation": "update" },
        "connections": [],
        "snapshot": { "format": "jpeg" },
        "activeConnectionId": null,
        "defaultConnection": null,
        "stoppedWatchers": []
    })
}

fn defaults_map() -> Map<String, Value> {
    match defaults() {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Where the Electron build keeps its files, given its userData folder
/// (`%APPDATA%\WinRaid` for the shipping build).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElectronPaths {
    /// `<userData>\WinRaid\config.json`, as `electron/config.js` resolves it.
    pub config_file: PathBuf,
    /// `<userData>\Local State`, the Chromium file holding
    /// `os_crypt.encrypted_key`.
    pub local_state: PathBuf,
}

impl ElectronPaths {
    /// Resolves both paths under `user_data`. Pure: touches no file.
    pub fn under(user_data: &Path) -> ElectronPaths {
        ElectronPaths {
            config_file: user_data.join("WinRaid").join("config.json"),
            local_state: user_data.join("Local State"),
        }
    }
}

/// Why a config operation failed. Never carries a secret value.
#[derive(Debug)]
pub enum ConfigError {
    /// Reading, writing or renaming the file failed.
    Io(std::io::Error),
    /// `config.json` exists but is not valid JSON, or its top level is not an
    /// object. The file is left untouched (it is not replaced by defaults).
    Parse(String),
    /// The renderer tried to write a top-level key outside
    /// [`CONFIG_SET_ALLOWLIST`]. Carries the refused top-level key.
    ForbiddenKey(String),
    /// The key is empty or has an empty segment (`""`, `"a..b"`, `".a"`,
    /// `"a."`).
    InvalidKey(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(error) => write!(formatter, "reading or writing config.json failed: {error}"),
            ConfigError::Parse(reason) => write!(formatter, "config.json could not be read: {reason}"),
            ConfigError::ForbiddenKey(key) => write!(formatter, "config key \"{key}\" may not be written from the renderer"),
            ConfigError::InvalidKey(key) => write!(formatter, "config key \"{key}\" is malformed"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// What a successful write reports back, mirroring the object
/// `setConfig()` returns in `electron/config.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SetOutcome {
    /// True when at least one non-empty secret was written in plaintext
    /// because no [`OsCrypt`] key is available (the Electron
    /// `{ warning: 'encryption-unavailable' }` case). The value is still
    /// stored, never faked behind an `enc:` prefix.
    pub encryption_warning: bool,
}

/// An open config file: the merged, decrypted in-memory view plus what is
/// needed to write it back.
pub struct Config {
    path: PathBuf,
    /// The merged view, passwords in plaintext.
    view: Map<String, Value>,
    crypto: Option<OsCrypt>,
    /// For every password in the file as last loaded or saved: what the view
    /// showed and what the file held, so an unchanged password is written
    /// back as it was.
    tracked: Vec<TrackedSecret>,
    issues: Vec<SecretIssue>,
}

impl std::fmt::Debug for Config {
    /// Must not print secret values.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let connections = match self.view.get("connections") {
            Some(Value::Array(connections)) => connections.len(),
            _ => 0,
        };
        formatter
            .debug_struct("Config")
            .field("path", &self.path)
            .field("keys", &self.view.len())
            .field("connections", &connections)
            .field("encryption_key", &self.crypto.is_some())
            .field("secret_issues", &self.issues.len())
            .finish_non_exhaustive()
    }
}

/// Identifies a connection record across writes: by its `id`, or by its
/// position when it has none.
#[derive(Clone, PartialEq, Eq)]
enum RecordKey {
    Id(String),
    Position(usize),
}

impl RecordKey {
    fn of(record: &Map<String, Value>, position: usize) -> RecordKey {
        match record.get("id").and_then(Value::as_str) {
            Some(id) => RecordKey::Id(id.to_string()),
            None => RecordKey::Position(position),
        }
    }
}

struct TrackedSecret {
    record: RecordKey,
    field: SecretField,
    /// The value the view held (plaintext, or `""` when undecryptable).
    view: Value,
    /// The value the file held.
    stored: Value,
}

impl Drop for TrackedSecret {
    fn drop(&mut self) {
        if let Value::String(plaintext) = &mut self.view {
            plaintext.zeroize();
        }
    }
}

/// Visits `connections[].{sftp,smb}.password` in file order, the slots
/// `applyToSensitive` in `electron/config.js` touches: a connection record
/// that is an object, a section that is an object, a `password` key present.
fn for_each_secret<E>(
    view: &mut Map<String, Value>,
    mut visit: impl FnMut(RecordKey, &str, SecretField, &mut Value) -> Result<(), E>,
) -> Result<(), E> {
    let Some(Value::Array(connections)) = view.get_mut("connections") else {
        return Ok(());
    };
    for (position, connection) in connections.iter_mut().enumerate() {
        let Value::Object(record) = connection else { continue };
        let key = RecordKey::of(record, position);
        let connection_id = record.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        for field in SecretField::ALL {
            let Some(Value::Object(section)) = record.get_mut(field.section()) else { continue };
            let Some(slot) = section.get_mut("password") else { continue };
            visit(key.clone(), &connection_id, field, slot)?;
        }
    }
    Ok(())
}

/// JavaScript truthiness of a JSON value; a missing value is falsy.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// `deepMerge` from `electron/config.js`, applied in place over the defaults:
/// an object merges into an object already there; anything else replaces.
/// Existing keys keep their position, new keys are appended.
fn deep_merge(base: &mut Map<String, Value>, overrides: Map<String, Value>) {
    for (key, value) in overrides {
        match value {
            Value::Object(nested) => match base.get_mut(&key) {
                Some(Value::Object(existing)) => deep_merge(existing, nested),
                _ => {
                    base.insert(key, Value::Object(nested));
                }
            },
            other => {
                base.insert(key, other);
            }
        }
    }
}

/// `migrateConfig` from `electron/config.js`.
fn migrate_legacy(view: &mut Map<String, Value>) {
    let has_local_folder = truthy(view.get("localFolder"));
    if !has_local_folder && !truthy(view.get("watcher")) {
        return;
    }
    if has_local_folder {
        let or_default = |value: Option<&Value>, fallback: Value| match value {
            None | Some(Value::Null) => fallback,
            Some(value) => value.clone(),
        };
        let carried = [
            ("localFolder", or_default(view.get("localFolder"), Value::Null)),
            ("operation", or_default(view.get("operation"), json!("copy"))),
            ("folderMode", or_default(view.get("folderMode"), json!("flat"))),
            ("extensions", or_default(view.get("extensions"), json!([]))),
        ];
        if let Some(Value::Array(connections)) = view.get_mut("connections") {
            if let Some(Value::Object(first)) = connections.first_mut() {
                for (key, value) in carried {
                    if !truthy(first.get(key)) {
                        first.insert(key.to_string(), value);
                    }
                }
            }
        }
        for key in ["localFolder", "operation", "folderMode", "extensions"] {
            view.shift_remove(key);
        }
    }
    view.shift_remove("watcher");
}

/// Splits a dotted key, refusing an empty key or an empty segment.
fn split_key(key: &str) -> Result<Vec<&str>, ConfigError> {
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return Err(ConfigError::InvalidKey(key.to_string()));
    }
    Ok(parts)
}

/// The assignment `setConfig()` makes: parents are created, and a parent
/// that is not an object is replaced with an empty one.
fn assign(view: &mut Map<String, Value>, parts: &[&str], value: Value) {
    let Some((last, parents)) = parts.split_last() else { return };
    let mut node = view;
    for part in parents {
        let child = node.entry(part.to_string()).or_insert(Value::Null);
        if !child.is_object() {
            *child = Value::Object(Map::new());
        }
        let Value::Object(next) = child else { return };
        node = next;
    }
    node.insert(last.to_string(), value);
}

/// Writes `bytes` to `path` atomically: a temporary file in the same
/// directory, flushed and synced, then renamed over `path`. The temporary
/// file is removed if anything fails.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = directory.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        rename_over(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `fs::rename` replaces the target on every platform. On Windows a reader
/// holding `config.json` open (the Electron build, an antivirus scan) makes
/// the replace fail briefly with access denied, so it is retried a few times.
fn rename_over(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::rename(from, to) {
            Err(error) if cfg!(windows) && error.kind() == ErrorKind::PermissionDenied && attempt < 10 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

fn parse_saved(bytes: &[u8]) -> Result<Map<String, Value>, ConfigError> {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(bytes);
    match serde_json::from_slice::<Value>(text) {
        Ok(Value::Object(saved)) => Ok(saved),
        Ok(_) => Err(ConfigError::Parse("the top level is not a JSON object".to_string())),
        // serde_json reports a position, never the text it failed on.
        Err(error) => Err(ConfigError::Parse(format!("invalid JSON ({error})"))),
    }
}

impl Config {
    /// Opens `path`.
    ///
    /// - Missing file: the view equals [`defaults()`]; nothing is written.
    /// - Existing file: the saved values are deep-merged over the defaults the
    ///   way `deepMerge` in `electron/config.js` does (a nested object merges
    ///   only when the key exists in the defaults as an object; arrays and
    ///   scalars replace), then the legacy top-level fields are migrated as
    ///   `migrateConfig` does (`localFolder`, `operation`, `folderMode`,
    ///   `extensions` move into the first connection when it lacks them;
    ///   those keys and `watcher` are removed from the top level).
    /// - Invalid JSON: [`ConfigError::Parse`].
    ///
    /// Every saved password is decrypted with `crypto` (see
    /// [`OsCrypt::decrypt_value`]). A password that cannot be decrypted,
    /// or an `enc:` value when `crypto` is `None`, does not fail the load: it
    /// reads as `""` in the view, is listed by [`Config::secret_issues`], and
    /// its original stored string is written back unchanged by later saves
    /// unless that password is changed.
    pub fn load(path: &Path, crypto: Option<OsCrypt>) -> Result<Config, ConfigError> {
        let mut view = defaults_map();
        match fs::read(path) {
            Ok(bytes) => {
                deep_merge(&mut view, parse_saved(&bytes)?);
                migrate_legacy(&mut view);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(ConfigError::Io(error)),
        }

        let mut tracked = Vec::new();
        let mut issues = Vec::new();
        let _ = for_each_secret::<()>(&mut view, |record, connection_id, field, slot| {
            let stored = slot.clone();
            if let Value::String(text) = &stored {
                if text.starts_with("enc:") {
                    let decrypted = match &crypto {
                        Some(crypto) => crypto.decrypt_value(text),
                        None => Err(SecretError::KeyUnavailable),
                    };
                    *slot = Value::String(match decrypted {
                        Ok(plaintext) => plaintext,
                        Err(error) => {
                            issues.push(SecretIssue { connection_id: connection_id.to_string(), field, error });
                            String::new()
                        }
                    });
                }
            }
            tracked.push(TrackedSecret { record, field, view: slot.clone(), stored });
            Ok(())
        });

        Ok(Config { path: path.to_path_buf(), view, crypto, tracked, issues })
    }

    /// The file this config was loaded from and saves to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The top-level value at `key`, borrowed.
    fn view_value(&self, key: &str) -> Option<&Value> {
        self.view.get(key)
    }

    /// The value a password gets in the file: an unchanged one keeps its
    /// stored form; a changed one is encrypted, or kept in plaintext with
    /// `warning` raised when there is no key.
    fn stored_form(
        &self,
        record: &RecordKey,
        field: SecretField,
        current: &Value,
        warning: &mut bool,
    ) -> Result<Value, ConfigError> {
        let unchanged = self
            .tracked
            .iter()
            .find(|secret| secret.record == *record && secret.field == field && secret.view == *current);
        if let Some(secret) = unchanged {
            return Ok(secret.stored.clone());
        }
        match current {
            Value::String(plaintext) if !plaintext.is_empty() => match &self.crypto {
                Some(crypto) => crypto
                    .encrypt_value(plaintext)
                    .map(Value::String)
                    .map_err(|error| ConfigError::Io(std::io::Error::other(error.to_string()))),
                None => {
                    *warning = true;
                    Ok(current.clone())
                }
            },
            other => Ok(other.clone()),
        }
    }

    /// Serialises the view in its on-disk form and writes it atomically.
    /// Returns the outcome plus the password tracking that matches what was
    /// written.
    fn write(&self) -> Result<(SetOutcome, Vec<TrackedSecret>), ConfigError> {
        let mut disk = self.view.clone();
        let mut tracked = Vec::new();
        let mut warning = false;
        for_each_secret(&mut disk, |record, _connection_id, field, slot| {
            let stored = self.stored_form(&record, field, slot, &mut warning)?;
            let view = std::mem::replace(slot, stored.clone());
            tracked.push(TrackedSecret { record, field, view, stored });
            Ok::<(), ConfigError>(())
        })?;
        let text = serde_json::to_string_pretty(&Value::Object(disk))
            .map_err(|error| ConfigError::Io(std::io::Error::other(error.to_string())))?;
        write_atomically(&self.path, text.as_bytes()).map_err(ConfigError::Io)?;
        Ok((SetOutcome { encryption_warning: warning }, tracked))
    }

    /// The saved passwords that could not be decrypted on load, one entry per
    /// value, in file order. Empty when every secret decrypted or was
    /// plaintext.
    pub fn secret_issues(&self) -> &[SecretIssue] {
        &self.issues
    }

    /// The whole merged view, passwords in plaintext (`getConfig()` with no
    /// key).
    pub fn get_all(&self) -> Value {
        Value::Object(self.view.clone())
    }

    /// The value at a dotted path (`"browse.cacheMode"`), or `None` when any
    /// segment is missing or a parent is not an object (`getConfig(key)`).
    pub fn get(&self, key: &str) -> Option<Value> {
        let mut parts = key.split('.');
        let mut node = self.view.get(parts.next()?)?;
        for part in parts {
            node = node.as_object()?.get(part)?;
        }
        Some(node.clone())
    }

    /// Sets a top-level key or dotted path and saves, with no allowlist
    /// check: for keys the backend owns (`knownHostKeys`, `stoppedWatchers`).
    ///
    /// Dotted paths create missing parents, and replace a parent that is not
    /// an object with an empty object first, as `setConfig()` does. Other
    /// keys are untouched.
    ///
    /// Passwords written here are encrypted on save: when a connection keeps
    /// its id and a password equals what the view held for it, the original
    /// stored string is written back unchanged (no re-encryption, and an
    /// undecryptable value is never lost); a changed non-empty password is
    /// encrypted with the [`OsCrypt`] key, or stored in plaintext with
    /// [`SetOutcome::encryption_warning`] set when there is no key; an empty
    /// password is stored as `""`.
    ///
    /// On [`ConfigError::InvalidKey`] or a failed save the in-memory view is
    /// left as it was before the call.
    pub fn set(&mut self, key: &str, value: Value) -> Result<SetOutcome, ConfigError> {
        let parts = split_key(key)?;
        let previous = self.view.clone();
        assign(&mut self.view, &parts, value);
        match self.write() {
            Ok((outcome, tracked)) => {
                self.tracked = tracked;
                Ok(outcome)
            }
            Err(error) => {
                self.view = previous;
                Err(error)
            }
        }
    }

    /// [`Config::set`] behind the renderer gate of `config:set` in
    /// `electron/main.js`: the top-level segment of `key` must be in
    /// [`CONFIG_SET_ALLOWLIST`], otherwise [`ConfigError::ForbiddenKey`] and
    /// neither the view nor the file changes.
    pub fn set_from_renderer(&mut self, key: &str, value: Value) -> Result<SetOutcome, ConfigError> {
        let parts = split_key(key)?;
        let top = parts[0];
        if !CONFIG_SET_ALLOWLIST.contains(&top) {
            return Err(ConfigError::ForbiddenKey(top.to_string()));
        }
        self.set(key, value)
    }

    /// Writes the current view to [`Config::path`] atomically (temporary file
    /// in the same directory, then rename), creating the parent directory if
    /// it is missing. Pretty-printed JSON with two-space indentation, keys in
    /// their original order, passwords in their stored form.
    pub fn save(&self) -> Result<SetOutcome, ConfigError> {
        self.write().map(|(outcome, _tracked)| outcome)
    }
}
