//! The decisions behind the per-connection trash: where a deleted item goes,
//! where it comes back to, what has aged out, and which folder an operation
//! roots itself at. Mirrors `electron/trash.js` and `electron/trash-context.js`;
//! carrying the moves out is [`crate::remote::remote_trash`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::RemoteError;

/// The trash folder's name inside the connection's chosen folder.
/// Dot-prefixed so every listing that hides dot-names hides it too.
pub const TRASH_DIR: &str = ".winraid-trash";

/// The record each entry directory carries next to the moved item.
pub const TRASH_META: &str = "meta.json";

/// How many `(restored N)` names a restore tries before giving up.
pub const MAX_RESTORE_ATTEMPTS: u32 = 1000;

/// One day in milliseconds.
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `meta.json` as `moveToTrash` writes it (pretty-printed, two spaces):
/// `{ id, originalPath, name, deletedAt, size, isDir }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashRecord {
    pub id: String,
    pub original_path: String,
    pub name: String,
    pub deleted_at: i64,
    pub size: u64,
    pub is_dir: bool,
}

/// One row of `remote:trashList`:
/// `{ id, originalPath, name, deletedAt, size, isDir, restorable }`. An entry
/// with no readable record has a null `originalPath`, its `deletedAt` taken
/// from the entry directory's mtime (null when unknown) and
/// `restorable: false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashListEntry {
    pub id: String,
    pub original_path: Option<String>,
    pub name: String,
    pub deleted_at: Option<i64>,
    pub size: u64,
    pub is_dir: bool,
    pub restorable: bool,
}

/// Absolute path of a connection's trash folder: `root` with trailing slashes
/// trimmed (`/` stays `/`) joined with [`TRASH_DIR`] (`trashRoot`).
pub fn trash_root(root: &str) -> String {
    let _ = root;
    unimplemented!()
}

/// True for exactly one harmless path segment (`isPathSegment`): 1 to 255
/// characters (UTF-16 code units in the JS; chars here), not `.` or `..`, no
/// `/` or `\`, no control characters (U+0000 to U+001F, U+007F).
pub fn is_path_segment(value: &str) -> bool {
    let _ = value;
    unimplemented!()
}

/// Absolute path of one entry's directory inside the trash (`entryDir`).
/// Fails with `Refused("Invalid trash entry")` when `id` is not a single
/// path segment.
pub fn entry_dir(root: &str, id: &str) -> Result<String, RemoteError> {
    let _ = (root, id);
    unimplemented!()
}

/// Where `path` goes when deleted: its own entry directory `id`, its own name
/// kept (`trashDestination`). Fails, touching nothing:
///
/// - `Refused("That item is already in the trash")` when any segment of
///   `path` is [`TRASH_DIR`];
/// - `Refused("The connection folder itself cannot be moved to the trash")`
///   when `path` (trailing slashes trimmed) is `/`, the root itself, or an
///   ancestor of the root;
/// - `Refused("Invalid trash entry")` when `id` is not a path segment.
pub fn trash_destination(root: &str, path: &str, id: &str) -> Result<String, RemoteError> {
    let _ = (root, path, id);
    unimplemented!()
}

/// Where a trashed entry comes back to (`restoreDestination`). `is_taken`
/// answers whether a candidate path is occupied; a taken path is never
/// returned. The original path comes first, then `<stem> (restored)<ext>`,
/// then `<stem> (restored 2)<ext>` up to [`MAX_RESTORE_ATTEMPTS`], where the
/// extension is the original name's last `.ext` for a file and empty for a
/// directory (a folder named `my.album` has no extension to keep). Fails with
/// `Refused("Could not find a free name to restore to")` when every
/// candidate is taken.
pub fn restore_destination(
    original_path: &str,
    is_dir: bool,
    is_taken: &dyn Fn(&str) -> bool,
) -> Result<String, RemoteError> {
    let _ = (original_path, is_dir, is_taken);
    unimplemented!()
}

/// Entries deleted at least `max_age_days` days before `now` (milliseconds),
/// in input order (`expiredEntries`). A limit of 0 keeps everything; an entry
/// with no `deleted_at` never expires.
pub fn expired_entries(entries: &[TrashListEntry], now: i64, max_age_days: u32) -> Vec<TrashListEntry> {
    let _ = (entries, now, max_age_days);
    unimplemented!()
}

/// Total bytes the trash holds (`trashSize`).
pub fn trash_size(entries: &[TrashListEntry]) -> u64 {
    let _ = entries;
    unimplemented!()
}

/// A connection's configured trash folder (`resolveTrashFolder`): the value
/// when it is a string with non-whitespace content (returned untrimmed),
/// otherwise `None` for missing, null, non-string, empty or blank.
pub fn resolve_trash_folder(raw: Option<&Value>) -> Option<String> {
    let _ = raw;
    unimplemented!()
}

/// What a trash list, restore or purge gets to work with (`trashContextFor`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashContext<D> {
    /// Resolving the connection failed; carries the message to show.
    Error(String),
    /// A valid connection with no trash folder configured. List treats it as
    /// an empty trash; restore and purge refuse with
    /// `"This connection has no trash folder configured."`.
    NoFolder,
    /// Rooted at the configured folder, never at the connection's own path.
    Ready { root: String, deps: D },
}

/// Combines the result of resolving a connection's primitives with its
/// configured folder: an error passes through whatever the folder, then a
/// missing folder is [`TrashContext::NoFolder`], otherwise
/// [`TrashContext::Ready`].
pub fn trash_context_for<D>(base: Result<D, String>, folder: Option<String>) -> TrashContext<D> {
    let _ = (base, folder);
    unimplemented!()
}
