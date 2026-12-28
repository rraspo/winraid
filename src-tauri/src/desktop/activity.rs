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
    let _ = user_data;
    unimplemented!()
}

/// The count `activity:tail` uses for its argument, after
/// `Number(n) || 50`: a positive JSON number (fractions truncated toward
/// zero) is used as is; a missing argument, `0`, null, or anything that is
/// not a JSON number gives `50`. A negative number also gives `50` (the
/// Electron build would pass it on to `slice`, which no caller relies on).
pub fn tail_count(arg: Option<&Value>) -> usize {
    let _ = arg;
    unimplemented!()
}

/// The path `activity:reveal` shows in Explorer: the argument when it is a
/// string with at least one non-whitespace character, otherwise `None`
/// (the handler then answers `{ ok: false }`).
pub fn reveal_target(arg: Option<&Value>) -> Option<&str> {
    let _ = arg;
    unimplemented!()
}

/// Why writing the history file failed.
#[derive(Debug)]
pub enum ActivityError {
    Io(String),
}

/// The feed, newest entry last internally.
pub struct ActivityStore {
    _state: (),
}

impl ActivityStore {
    /// A store with no file behind it (history lives only for this run).
    pub fn in_memory(clock: Arc<dyn Clock>) -> ActivityStore {
        let _ = clock;
        unimplemented!()
    }

    /// A store backed by `file`, loading the history recorded by earlier
    /// runs of either build. A missing, empty, truncated or otherwise
    /// unparseable file, or one whose `entries` is not an array, loads as an
    /// empty history (never an error, and the file is not rewritten until
    /// the next change). Only the newest [`ACTIVITY_CAP`] entries are kept.
    /// Ids handed out from here on continue above the largest numeric `id`
    /// read back (entries without a numeric id count as 0).
    pub fn open(file: &Path, clock: Arc<dyn Clock>) -> ActivityStore {
        let _ = (file, clock);
        unimplemented!()
    }

    /// Appends `entry` (an object), stamping it with the next id (always
    /// greater than every id handed out before, across restarts) and `ts`
    /// from the clock; an `id` or `ts` already in `entry` is overwritten.
    /// Drops the oldest entries past [`ACTIVITY_CAP`], marks the store dirty
    /// and returns the stamped entry: the `activity:entry` event payload.
    pub fn push(&mut self, entry: Value) -> Value {
        let _ = entry;
        unimplemented!()
    }

    /// Up to `n` entries, newest first.
    pub fn tail(&self, n: usize) -> Vec<Value> {
        let _ = n;
        unimplemented!()
    }

    /// Empties the history and marks the store dirty, so the next flush
    /// writes `{"entries":[]}`.
    pub fn clear(&mut self) {
        unimplemented!()
    }

    /// Writes the history to the file now if anything changed since the last
    /// write (no-op for an in-memory store or a clean one).
    pub fn flush(&mut self) -> Result<(), ActivityError> {
        unimplemented!()
    }
}
