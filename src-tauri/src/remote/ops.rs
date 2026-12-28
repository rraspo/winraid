//! The single-path remote writes: move (and rename), copy, delete and
//! create folder. Mirrors `electron/remote-move.js`, `electron/remote-copy.js`,
//! `electron/remote-delete.js` and the `remote:mkdir` handler.

use serde::Serialize;

use super::{OpContext, RemoteError, RemoteSession, WarnFn};

/// The message every copy failure shows when it traces back to the connection
/// having no server-side exec at all (`NO_EXEC_MESSAGE`).
pub const NO_EXEC_MESSAGE: &str = "This connection cannot run commands on the server, so files cannot be copied here. Cut and paste still works on this connection.";

/// How a move or copy went through: `"ssh mv"`, `"sftp rename"` or
/// `"ssh cp"`.
pub type Via = &'static str;

/// `moveRemotePath` / `copyRemotePath`'s `{ ok, via }` or
/// `{ ok: false, error, via }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathOpOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub via: Via,
}

/// `deleteRemote`'s `{ ok: true, trashed: false }` or
/// `{ ok: true, trashed: true, trashPath }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteOutcome {
    pub ok: bool,
    pub trashed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trash_path: Option<String>,
}

/// The app's only way to move or rename a remote path (`moveRemotePath`).
///
/// `mv -- <src> <dst>` (both quoted with [`crate::remote::shell_quote::sh_quote`])
/// over exec comes first, because it survives a cross-device move on a
/// mergerfs union where an SFTP rename fails. Exit 0 is `{ ok, via: "ssh mv" }`.
/// No exec, a refused channel, a lost stream, a non-zero exit (warned with
/// its trimmed stderr) or a path that cannot be quoted all fall back to an
/// SFTP rename: `{ ok, via: "sftp rename" }`, or `{ ok: false, error: <rename
/// message>, via: "sftp rename" }`. Never fails: the outcome carries it.
pub async fn move_remote_path<S: RemoteSession>(
    session: &S,
    src_path: &str,
    dst_path: &str,
    warn: WarnFn<'_>,
) -> PathOpOutcome {
    let _ = (session, src_path, dst_path, warn);
    unimplemented!()
}

/// The app's only remote copy: `cp -r -- <src> <dst>` over exec
/// (`copyRemotePath`). SFTP has no copy, so there is no fallback.
///
/// - exit 0: `{ ok, via: "ssh cp" }`;
/// - non-zero exit: `{ ok: false, error: <trimmed stderr>, via }`, or
///   `"cp exited with code N"` when stderr is blank;
/// - no exec, a refused channel or a stream error: `{ ok: false, error:
///   NO_EXEC_MESSAGE, via: "ssh cp" }`.
///
/// Never fails: the outcome carries it.
pub async fn copy_remote_path<S: RemoteSession>(
    session: &S,
    src_path: &str,
    dst_path: &str,
    warn: WarnFn<'_>,
) -> PathOpOutcome {
    let _ = (session, src_path, dst_path, warn);
    unimplemented!()
}

/// A remote delete (`deleteRemote`): permanent unless the connection has a
/// trash folder.
///
/// - `trash_folder` missing or blank: a file is unlinked, a directory removed
///   recursively ([`crate::remote::sftp_helpers::sftp_rm_rf`]);
///   `{ ok: true, trashed: false }`.
/// - otherwise the item goes through
///   [`crate::remote::remote_trash::move_to_trash`] rooted at `trash_folder`
///   (as given, untrimmed); `{ ok: true, trashed: true, trashPath }`.
///
/// A failed move into the trash fails the delete with that error and never
/// falls back to a permanent delete: the item stays where it was. A `path`
/// failing `validate_remote_path` is `Refused("Invalid remote path")` with no
/// session call.
pub async fn delete_remote<S: RemoteSession>(
    ctx: &OpContext<'_, S>,
    trash_folder: Option<&str>,
    path: &str,
    is_dir: bool,
) -> Result<DeleteOutcome, RemoteError> {
    let _ = (ctx, trash_folder, path, is_dir);
    unimplemented!()
}

/// Creates one remote folder (`remote:mkdir`). A path failing
/// `validate_remote_path` is `Refused("Invalid remote path")` with no session
/// call; a session failure (exists, parent missing) carries its message.
pub async fn make_dir<S: RemoteSession>(session: &S, path: &str) -> Result<(), RemoteError> {
    let _ = (session, path);
    unimplemented!()
}
