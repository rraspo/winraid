//! The structured activity feed (uploads, moves, deletes, ...) shown on the
//! Activity screen and the Dashboard, mirroring `electron/activity.js` and the
//! `activity:*` handlers in `electron/main.js`.
//!
//! On disk it is `<userData>/activity.json`, the same file and format the
//! Electron build reads and writes, so either build shows the history the
//! other recorded: one compact JSON object `{"entries":[...]}` with entries
//! oldest first. Each entry is the object it was pushed with plus a numeric
//! `id` and an epoch-millisecond `ts`; keys the Rust side does not know are
//! kept as they are.
//!
//! Writes are atomic: the content goes to `activity.json.tmp`, which is then
//! renamed over `activity.json`, so no half-written history is ever left
//! behind. The Electron build coalesces bursts with a 200 ms debounce; here a
//! change marks the store dirty and [`ActivityStore::flush`] writes it (the
//! shell flushes on a short timer and on quit).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::clock::Clock;

/// Most entries kept, in memory and on disk; the oldest are dropped first.
pub const ACTIVITY_CAP: usize = 500;

/// `<user_data>/activity.json`. Pure: touches no file.
pub fn activity_file(user_data: &Path) -> PathBuf {
    user_data.join("activity.json")
}

/// The count `activity:tail` uses for its argument, after
/// `Number(n) || 50`: a positive JSON number (fractions truncated toward
/// zero) is used as is; a missing argument, `0`, null, or anything that is
/// not a JSON number gives `50`. A negative number also gives `50` (the
/// Electron build would pass it on to `slice`, which no caller relies on).
pub fn tail_count(arg: Option<&Value>) -> usize {
    match arg.and_then(Value::as_f64).map(f64::trunc) {
        Some(count) if count >= 1.0 => count as usize,
        _ => 50,
    }
}

/// The path `activity:reveal` shows in Explorer: the argument when it is a
/// string with at least one non-whitespace character, otherwise `None`
/// (the handler then answers `{ ok: false }`).
pub fn reveal_target(arg: Option<&Value>) -> Option<&str> {
    arg.and_then(Value::as_str).filter(|path| !path.trim().is_empty())
}

/// Why writing the history file failed.
#[derive(Debug)]
pub enum ActivityError {
    Io(String),
}

/// The feed, newest entry last internally.
pub struct ActivityStore {
    file: Option<PathBuf>,
    clock: Arc<dyn Clock>,
    entries: Vec<Value>,
    last_id: u64,
    dirty: bool,
}

/// The entries of an `activity.json` text, or none when it does not parse or
/// `entries` is not an array.
fn read_entries(text: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(mut root)) => match root.remove("entries") {
            Some(Value::Array(entries)) => entries,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `Number(entry.id) || 0` for the ids this side writes: a positive numeric
/// id, anything else 0.
fn numeric_id(entry: &Value) -> u64 {
    match entry.get("id").and_then(Value::as_f64) {
        Some(id) if id.is_finite() && id >= 1.0 => id as u64,
        _ => 0,
    }
}

impl ActivityStore {
    /// A store with no file behind it (history lives only for this run).
    pub fn in_memory(clock: Arc<dyn Clock>) -> ActivityStore {
        ActivityStore { file: None, clock, entries: Vec::new(), last_id: 0, dirty: false }
    }

    /// A store backed by `file`, loading the history recorded by earlier
    /// runs of either build. A missing, empty, truncated or otherwise
    /// unparseable file, or one whose `entries` is not an array, loads as an
    /// empty history (never an error, and the file is not rewritten until
    /// the next change). Only the newest [`ACTIVITY_CAP`] entries are kept.
    /// Ids handed out from here on continue above the largest numeric `id`
    /// read back (entries without a numeric id count as 0).
    pub fn open(file: &Path, clock: Arc<dyn Clock>) -> ActivityStore {
        let mut entries = std::fs::read_to_string(file).map(|text| read_entries(&text)).unwrap_or_default();
        if entries.len() > ACTIVITY_CAP {
            entries.drain(..entries.len() - ACTIVITY_CAP);
        }
        let last_id = entries.iter().map(numeric_id).max().unwrap_or(0);
        ActivityStore { file: Some(file.to_path_buf()), clock, entries, last_id, dirty: false }
    }

    /// Appends `entry` (an object), stamping it with the next id (always
    /// greater than every id handed out before, across restarts) and `ts`
    /// from the clock; an `id` or `ts` already in `entry` is overwritten.
    /// Drops the oldest entries past [`ACTIVITY_CAP`], marks the store dirty
    /// and returns the stamped entry: the `activity:entry` event payload.
    pub fn push(&mut self, entry: Value) -> Value {
        let mut stamped = match entry {
            Value::Object(fields) => fields,
            _ => serde_json::Map::new(),
        };
        self.last_id += 1;
        stamped.insert("id".to_string(), Value::from(self.last_id));
        stamped.insert("ts".to_string(), Value::from(self.clock.now().epoch_ms));
        let stamped = Value::Object(stamped);
        self.entries.push(stamped.clone());
        if self.entries.len() > ACTIVITY_CAP {
            self.entries.drain(..self.entries.len() - ACTIVITY_CAP);
        }
        self.dirty = true;
        stamped
    }

    /// Up to `n` entries, newest first.
    pub fn tail(&self, n: usize) -> Vec<Value> {
        self.entries.iter().rev().take(n).cloned().collect()
    }

    /// Empties the history and marks the store dirty, so the next flush
    /// writes `{"entries":[]}`.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dirty = true;
    }

    /// Writes the history to the file now if anything changed since the last
    /// write (no-op for an in-memory store or a clean one).
    pub fn flush(&mut self) -> Result<(), ActivityError> {
        let Some(file) = self.file.as_ref() else { return Ok(()) };
        if !self.dirty {
            return Ok(());
        }
        let mut tmp_name = file.as_os_str().to_os_string();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let text = serde_json::to_string(&serde_json::json!({ "entries": self.entries }))
            .map_err(|error| ActivityError::Io(error.to_string()))?;
        std::fs::write(&tmp, text)
            .map_err(|error| ActivityError::Io(format!("{} could not be written: {error}", tmp.display())))?;
        std::fs::rename(&tmp, file)
            .map_err(|error| ActivityError::Io(format!("{} could not be replaced: {error}", file.display())))?;
        self.dirty = false;
        Ok(())
    }
}
