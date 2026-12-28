//! Carrying out trash operations over a session: move into the trash, list,
//! restore, purge, and the save-time check of a trash folder. Mirrors
//! `electron/remote-trash.js` and `electron/trash-folder-check.js`; the
//! decisions themselves live in [`crate::remote::trash`].

use serde::Serialize;

use super::trash::{TrashListEntry, TrashRecord};
use super::{OpContext, RemoteError, RemoteSession};

/// What [`move_to_trash`] did: the record written and where the item now is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashMove {
    pub entry: TrashRecord,
    pub trash_path: String,
}

/// `remote:trashRestore`'s `{ restoredPath, renamed }`: `renamed` is true when
/// the original name was taken and the entry landed beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOutcome {
    pub restored_path: String,
    pub renamed: bool,
}

/// One entry a purge could not remove: `{ id, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PurgeFailure {
    pub id: String,
    pub error: String,
}

/// `purgeTrash`'s `{ purged, errors }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PurgeOutcome {
    pub purged: usize,
    pub errors: Vec<PurgeFailure>,
}

/// `checkTrashFolder`'s `{ ok: true }` or `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrashFolderCheck {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Moves `remote_path` into its own trash entry under `root` and records it
/// (`moveToTrash`).
///
/// 1. The destination comes from [`crate::remote::trash::trash_destination`]
///    with a fresh `ctx.new_id()`; a refusal there fails before any session
///    call.
/// 2. The size is measured: a file by `stat`, a directory by
///    `du -sb -- <quoted path>` over exec (first number of stdout on exit 0).
///    Anything that does not answer records 0; sizing never blocks a delete.
/// 3. The entry directory is created, parents included.
/// 4. The item is moved with [`crate::remote::ops::move_remote_path`]. When
///    the move fails the now-empty entry directory is removed again (a
///    failure there is only warned) and the operation fails with the move's
///    error; the item stays exactly where it was. Nothing is ever unlinked.
/// 5. `meta.json` is written with `{ id, originalPath, name, deletedAt: now(),
///    size, isDir }`. A failed write is only warned: the item is safe in the
///    trash and lists as not restorable.
pub async fn move_to_trash<S: RemoteSession>(
    ctx: &OpContext<'_, S>,
    root: &str,
    remote_path: &str,
    is_dir: bool,
) -> Result<TrashMove, RemoteError> {
    let _ = (ctx, root, remote_path, is_dir);
    unimplemented!()
}

/// Every entry in the connection's trash, newest first (`listTrash`); entries
/// without a `deleted_at` sort last. A missing trash folder is an empty list;
/// any other read error fails.
///
/// Only directories whose name is a path segment are entries. A `meta.json`
/// counts only when it parses and its `originalPath` passes
/// `validate_remote_path`, its `name` is a path segment equal to the last
/// segment of `originalPath`, and `deletedAt` is a finite number; the entry id
/// is always the directory name, whatever the record says. An entry with no
/// usable record still lists (see [`TrashListEntry`]), named after the first
/// child that is a path segment other than `meta.json` (or its id when
/// there is none), sized by that child when it is a file, so it can still be
/// purged.
pub async fn list_trash<S: RemoteSession>(session: &S, root: &str) -> Result<Vec<TrashListEntry>, RemoteError> {
    let _ = (session, root);
    unimplemented!()
}

/// Moves entry `id` back (`restoreFromTrash`), onto a renamed path when its
/// original name is taken (names taken are read from the original folder; a
/// missing folder is recreated, parents included). Fails, moving nothing:
///
/// - `Refused("Invalid trash entry")` for an id that is not a path segment;
/// - `Refused("This item cannot be restored because its trash record is missing
///   or unreadable. It can still be deleted permanently.")` when the entry has
///   no usable record.
///
/// After the move, `meta.json` and the entry directory are removed; a failure
/// there is only warned.
pub async fn restore_from_trash<S: RemoteSession>(
    ctx: &OpContext<'_, S>,
    root: &str,
    id: &str,
) -> Result<RestoreOutcome, RemoteError> {
    let _ = (ctx, root, id);
    unimplemented!()
}

/// Permanently deletes entry `id`, or everything in the trash when `id` is
/// `None` (`purgeTrash`).
///
/// With an id: `Refused("Invalid trash entry")` for a non-segment id, then the
/// entry directory is removed recursively; `{ purged: 1, errors: [] }`.
/// Without: a missing trash is `{ purged: 0, errors: [] }`; every child whose
/// name is a path segment is removed (recursively for a directory), and a
/// child that fails is reported in `errors` while the rest carry on.
pub async fn purge_trash<S: RemoteSession>(
    session: &S,
    root: &str,
    id: Option<&str>,
) -> Result<PurgeOutcome, RemoteError> {
    let _ = (session, root, id);
    unimplemented!()
}

/// Proves a candidate trash folder is instant to delete into before it is
/// saved (`checkTrashFolder`). Never fails; every refusal is an outcome:
///
/// - `folder` failing `validate_remote_path`: `"Enter an absolute remote
///   folder."`, without touching the NAS;
/// - `folder` inside an existing trash (a [`crate::remote::trash::TRASH_DIR`]
///   segment): `"Choose a folder outside an existing trash."`, untouched;
/// - `stat` says no such file: `"That folder does not exist."` (never created);
///   not a directory: `"That path is not a folder."`; any other stat error:
///   its message.
///
/// Then a probe `.winraid-trash-check-<new_id()>` is written (empty) in
/// `root` and renamed into `<folder>/.winraid-trash/` (created if missing). A
/// rename refused with permission denied gives `"No permission to write to that
/// folder."`; any other refusal gives `"Every delete would have to copy the
/// file into this folder instead of moving it instantly."`. A failed probe
/// write gives its message. The probe is removed from wherever it ended up,
/// whatever the outcome.
pub async fn check_trash_folder<S: RemoteSession>(
    session: &S,
    new_id: &(dyn Fn() -> String + Send + Sync),
    root: &str,
    folder: &str,
) -> TrashFolderCheck {
    let _ = (session, new_id, root, folder);
    unimplemented!()
}
