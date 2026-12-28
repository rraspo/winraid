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

use std::path::PathBuf;

use serde_json::Value;

/// The cache file's name.
pub const SIZE_CACHE_FILE: &str = "size-cache.json";

/// The cache at one path. Safe to share between threads.
//
// The path is what the store needs; its lock against concurrent saves is
// added alongside it.
#[allow(dead_code)]
pub struct SizeCacheStore {
    path: PathBuf,
}

impl SizeCacheStore {
    /// A store over `path`; nothing is read or created yet.
    pub fn new(path: PathBuf) -> SizeCacheStore {
        SizeCacheStore { path }
    }

    /// What was saved for the connection, `None` when nothing was, when the id
    /// is blank, when the file is missing, or when it does not parse as a JSON
    /// object (`size:load-cache` answers `null`). A saved `null` also loads as
    /// `None`.
    pub fn load(&self, _connection_id: &str) -> Option<Value> {
        todo!("read the file and pick the connection's entry")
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
    pub fn save(&self, _connection_id: &str, _data: Value) -> bool {
        todo!("merge the entry into the file and write it atomically")
    }
}

/// The `{ ok }` payload of `size:save-cache`.
pub fn save_payload(_saved: bool) -> Value {
    todo!("{{ ok: true }} / {{ ok: false }}")
}
