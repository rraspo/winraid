//! Carrying out trash operations over a session: move into the trash, list,
//! restore, purge, and the save-time check of a trash folder. Mirrors
//! `electron/remote-trash.js` and `electron/trash-folder-check.js`; the
//! decisions themselves live in [`crate::remote::trash`].

use serde::Serialize;

use serde_json::Value;

use super::ops::move_remote_path;
use super::paths::{base_name, join_remote, parent_dir, trim_trailing_slashes};
use super::sftp_helpers::sftp_rm_rf;
use super::shell_quote::sh_quote;
use super::trash::{
    entry_dir, is_path_segment, restore_destination, trash_destination, trash_root, TrashListEntry, TrashRecord,
    TRASH_DIR, TRASH_META,
};
use super::{
    is_valid_remote_path, js_truthy, FileAttrs, OpContext, RemoteError, RemoteSession, SessionError, SessionErrorKind, S_IFDIR,
    S_IFMT,
};

fn is_dir_mode(attrs: &FileAttrs) -> bool {
    attrs.mode.unwrap_or(0) & S_IFMT == S_IFDIR
}

/// Creates `path` and any missing parents (`ensureDir`).
pub(crate) async fn ensure_dir<S: RemoteSession>(session: &S, path: &str) -> Result<(), SessionError> {
    let mut missing = Vec::new();
    let mut current = path.to_string();
    loop {
        match session.stat(&current).await {
            Ok(_) => break,
            Err(error) if error.kind == SessionErrorKind::NoSuchFile => {
                let parent = parent_dir(&current);
                missing.push(current.clone());
                if parent == current {
                    break;
                }
                current = parent;
            }
            Err(error) => return Err(error),
        }
    }
    for dir in missing.into_iter().rev() {
        session.mkdir(&dir).await?;
    }
    Ok(())
}

/// Bytes `path` holds; 0 whenever the server does not answer.
async fn measure_size<S: RemoteSession>(session: &S, path: &str, is_dir: bool) -> u64 {
    if !is_dir {
        return session.stat(path).await.ok().and_then(|attrs| attrs.size).unwrap_or(0);
    }
    let Ok(quoted) = sh_quote(path) else { return 0 };
    match session.exec(&format!("du -sb -- {quoted}")).await {
        Ok(output) if output.code == 0 => {
            let text = output.stdout.trim();
            let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        }
        _ => 0,
    }
}

/// The entry's record when it is well formed (`readManifest`).
async fn read_manifest<S: RemoteSession>(session: &S, dir: &str, id: &str) -> Option<TrashListEntry> {
    let bytes = session.read_file(&join_remote(dir, TRASH_META)).await.ok()?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    let original_path = parsed.get("originalPath")?.as_str()?;
    let name = parsed.get("name")?.as_str()?;
    let deleted_at = parsed.get("deletedAt")?.as_f64().filter(|value| value.is_finite())?;
    if !is_valid_remote_path(original_path) || !is_path_segment(name) || base_name(original_path) != name {
        return None;
    }
    let size = parsed.get("size").and_then(Value::as_f64).filter(|value| value.is_finite() && *value > 0.0);
    Some(TrashListEntry {
        id: id.to_string(),
        original_path: Some(original_path.to_string()),
        name: name.to_string(),
        deleted_at: Some(deleted_at as i64),
        size: size.map_or(0, |value| value as u64),
        is_dir: js_truthy(parsed.get("isDir")),
        restorable: true,
    })
}

/// An entry with no usable record, described from what it holds
/// (`describeUnrecorded`).
async fn describe_unrecorded<S: RemoteSession>(session: &S, dir: &str, id: &str, attrs: &FileAttrs) -> TrashListEntry {
    let children = session.read_dir(dir).await.unwrap_or_default();
    let payload = children.into_iter().find(|child| child.filename != TRASH_META && is_path_segment(&child.filename));
    let payload_is_dir = payload.as_ref().is_some_and(|child| is_dir_mode(&child.attrs));
    TrashListEntry {
        id: id.to_string(),
        original_path: None,
        name: payload.as_ref().map_or_else(|| id.to_string(), |child| child.filename.clone()),
        deleted_at: attrs.mtime.filter(|mtime| *mtime != 0).map(|mtime| mtime as i64 * 1000),
        size: match &payload {
            Some(child) if !payload_is_dir => child.attrs.size.unwrap_or(0),
            _ => 0,
        },
        is_dir: payload_is_dir,
        restorable: false,
    }
}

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
    let session = ctx.session;
    let original_path = trim_trailing_slashes(remote_path);
    let trash_path = trash_destination(root, &original_path, &(ctx.new_id)())?;
    let dir = parent_dir(&trash_path);
    let id = base_name(&dir);

    let size = measure_size(session, &original_path, is_dir).await;
    ensure_dir(session, &dir).await?;

    let moved = move_remote_path(session, &original_path, &trash_path, ctx.warn).await;
    if !moved.ok {
        if let Err(error) = session.rmdir(&dir).await {
            (ctx.warn)(&format!("Could not remove empty trash entry {dir}: {}", error.message));
        }
        return Err(RemoteError::Refused(moved.error.unwrap_or_default()));
    }

    let entry = TrashRecord {
        id,
        original_path,
        name: base_name(&trash_path),
        deleted_at: (ctx.now)(),
        size,
        is_dir,
    };
    let record = serde_json::to_string_pretty(&entry).unwrap_or_default();
    if let Err(error) = session.write_file(&join_remote(&dir, TRASH_META), record.as_bytes()).await {
        (ctx.warn)(&format!("Moved to trash but could not write its record ({}): {trash_path}", error.message));
    }
    Ok(TrashMove { entry, trash_path })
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
    let base = trash_root(root);
    let items = match session.read_dir(&base).await {
        Ok(items) => items,
        Err(error) if error.kind == SessionErrorKind::NoSuchFile => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut entries = Vec::new();
    for item in items {
        if !is_dir_mode(&item.attrs) || !is_path_segment(&item.filename) {
            continue;
        }
        let dir = join_remote(&base, &item.filename);
        let entry = match read_manifest(session, &dir, &item.filename).await {
            Some(entry) => entry,
            None => describe_unrecorded(session, &dir, &item.filename, &item.attrs).await,
        };
        entries.push(entry);
    }
    entries.sort_by(|left, right| right.deleted_at.unwrap_or(0).cmp(&left.deleted_at.unwrap_or(0)));
    Ok(entries)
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
    let session = ctx.session;
    let dir = entry_dir(root, id)?;
    let entry = read_manifest(session, &dir, id).await.ok_or_else(|| {
        RemoteError::Refused(
            "This item cannot be restored because its trash record is missing or unreadable. It can still be deleted permanently."
                .to_string(),
        )
    })?;
    let original_path = entry.original_path.clone().unwrap_or_default();

    let parent = parent_dir(&original_path);
    let mut taken = std::collections::HashSet::new();
    match session.read_dir(&parent).await {
        Ok(children) => {
            for child in children {
                taken.insert(join_remote(&parent, &child.filename));
            }
        }
        Err(error) if error.kind == SessionErrorKind::NoSuchFile => ensure_dir(session, &parent).await?,
        Err(error) => return Err(error.into()),
    }

    let restored_path = restore_destination(&original_path, entry.is_dir, &|candidate| taken.contains(candidate))?;
    let moved = move_remote_path(session, &join_remote(&dir, &entry.name), &restored_path, ctx.warn).await;
    if !moved.ok {
        return Err(RemoteError::Refused(moved.error.unwrap_or_default()));
    }

    let cleared = match session.unlink(&join_remote(&dir, TRASH_META)).await {
        Ok(()) => session.rmdir(&dir).await,
        Err(error) => Err(error),
    };
    if let Err(error) = cleared {
        (ctx.warn)(&format!("Restored {restored_path} but could not clear its trash entry {dir}: {}", error.message));
    }
    let renamed = restored_path != original_path;
    Ok(RestoreOutcome { restored_path, renamed })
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
    if let Some(id) = id {
        sftp_rm_rf(session, &entry_dir(root, id)?).await?;
        return Ok(PurgeOutcome { purged: 1, errors: Vec::new() });
    }
    let base = trash_root(root);
    let items = match session.read_dir(&base).await {
        Ok(items) => items,
        Err(error) if error.kind == SessionErrorKind::NoSuchFile => {
            return Ok(PurgeOutcome { purged: 0, errors: Vec::new() })
        }
        Err(error) => return Err(error.into()),
    };
    let mut purged = 0;
    let mut errors = Vec::new();
    for item in items {
        if !is_path_segment(&item.filename) {
            continue;
        }
        let path = join_remote(&base, &item.filename);
        let removed = if is_dir_mode(&item.attrs) {
            sftp_rm_rf(session, &path).await
        } else {
            session.unlink(&path).await.map_err(RemoteError::from)
        };
        match removed {
            Ok(()) => purged += 1,
            Err(error) => errors.push(PurgeFailure { id: item.filename, error: error.to_string() }),
        }
    }
    Ok(PurgeOutcome { purged, errors })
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
    let refuse = |message: &str| TrashFolderCheck { ok: false, error: Some(message.to_string()) };
    if !is_valid_remote_path(folder) {
        return refuse("Enter an absolute remote folder.");
    }
    if folder.split('/').any(|segment| segment == TRASH_DIR) {
        return refuse("Choose a folder outside an existing trash.");
    }
    match session.stat(folder).await {
        Ok(attrs) if !is_dir_mode(&attrs) => return refuse("That path is not a folder."),
        Ok(_) => {}
        Err(error) if error.kind == SessionErrorKind::NoSuchFile => return refuse("That folder does not exist."),
        Err(error) => return refuse(&error.message),
    }

    let probe_name = format!(".winraid-trash-check-{}", new_id());
    let probe_path = join_remote(root, &probe_name);
    let dest_dir = trash_root(folder);
    let dest_path = join_remote(&dest_dir, &probe_name);

    if let Err(error) = session.write_file(&probe_path, b"").await {
        return refuse(&error.message);
    }
    let _ = session.mkdir(&dest_dir).await;
    let renamed = session.rename(&probe_path, &dest_path).await;
    let _ = session.unlink(&probe_path).await;
    let _ = session.unlink(&dest_path).await;
    match renamed {
        Ok(()) => TrashFolderCheck { ok: true, error: None },
        Err(error) if error.kind == SessionErrorKind::PermissionDenied => {
            refuse("No permission to write to that folder.")
        }
        Err(_) => refuse("Every delete would have to copy the file into this folder instead of moving it instantly."),
    }
}
