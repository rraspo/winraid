//! `size-cache.json` in the user-data folder: the last finished scan per
//! connection, so the Size view opens on its previous result. Ports the
//! `size:load-cache` and `size:save-cache` handlers.
//!
//! The file format is the Electron build's and must keep loading: one JSON
//! object keyed by connection id, each value whatever the renderer saved
//! (`{ tree, scanMeta }`: the legend tree of [`super::tools::LevelEntry`]
//! nodes with `children`, and `{ totalFolders, elapsedMs, scannedAt }`),
//! written compact (no indentation). Values are opaque here: every key of
//! every entry, known or not, survives a save unchanged and in order.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

/// The cache file's name.
pub const SIZE_CACHE_FILE: &str = "size-cache.json";

/// The cache at one path. Safe to share between threads.
pub struct SizeCacheStore {
    path: PathBuf,
    /// Serialises read-modify-write cycles so concurrent saves keep each
    /// other's entries.
    writing: Mutex<()>,
}

impl SizeCacheStore {
    /// A store over `path`; nothing is read or created yet.
    pub fn new(path: PathBuf) -> SizeCacheStore {
        SizeCacheStore { path, writing: Mutex::new(()) }
    }

    /// What was saved for the connection, `None` when nothing was, when the id
    /// is blank, when the file is missing, or when it does not parse as a JSON
    /// object (`size:load-cache` answers `null`). A saved `null` also loads as
    /// `None`.
    pub fn load(&self, connection_id: &str) -> Option<Value> {
        if connection_id.trim().is_empty() {
            return None;
        }
        let mut cache = read_cache(&self.path)?;
        match cache.remove(connection_id) {
            Some(Value::Null) | None => None,
            Some(entry) => Some(entry),
        }
    }

    /// Saves `data` for the connection, keeping every other connection's
    /// entry and every other top-level key as they were
    /// (`size:save-cache`). Returns `false` for a blank id and when the file
    /// cannot be written (the Electron build reported success for a failed
    /// write; here the failure is visible). Contract:
    ///
    /// - Compact JSON, no trailing newline needed.
    /// - Atomic: written to a temporary file in the same folder and renamed
    ///   over the cache, so a crash or a concurrent reader never sees a
    ///   half-written file; no temporary file is left behind.
    /// - Concurrent saves (from any threads) never lose each other's entries.
    /// - A missing file is created; an existing file that does not parse as a
    ///   JSON object is replaced (the cache can be rebuilt by scanning).
    pub fn save(&self, connection_id: &str, data: Value) -> bool {
        if connection_id.trim().is_empty() {
            return false;
        }
        let _writing = self.writing.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut cache = read_cache(&self.path).unwrap_or_default();
        cache.insert(connection_id.to_string(), data);
        let Ok(bytes) = serde_json::to_vec(&Value::Object(cache)) else { return false };
        match write_atomically(&self.path, &bytes) {
            Ok(()) => true,
            Err(error) => {
                eprintln!("[size-cache] could not write {}: {error}", self.path.display());
                false
            }
        }
    }
}

/// The cache file as an object; `None` when it is missing, unreadable or not
/// a JSON object.
fn read_cache(path: &Path) -> Option<Map<String, Value>> {
    let bytes = fs::read(path).ok()?;
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(&bytes);
    match serde_json::from_slice::<Value>(text) {
        Ok(Value::Object(cache)) => Some(cache),
        _ => None,
    }
}

/// A temporary file beside `path`, synced, then renamed over it. The folder
/// must already exist; the temporary file is removed when anything fails.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let file_name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = directory.join(format!(".{file_name}.{}.{}.tmp", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_over(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// `fs::rename` replaces the target on every platform; on Windows a reader
/// holding the file open makes that fail briefly with access denied.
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

/// The `{ ok }` payload of `size:save-cache`.
pub fn save_payload(saved: bool) -> Value {
    json!({ "ok": saved })
}
