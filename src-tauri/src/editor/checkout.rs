//! `remote:checkout`: recreate a remote folder's sub-folders on this computer.

use std::path::{Path, PathBuf};

use crate::remote::paths::checkout_target;
use crate::remote::sftp_helpers::remote_walk_create;
use crate::remote::{check_remote_path, RemoteError, RemoteSession};

/// Recreates the folder structure under `remote_path` as local folders and
/// returns every local folder created, the checkout's own folder first, each
/// parent before its children (`{ ok: true, created }` of the handler).
///
/// - `remote_path` must pass [`crate::config::validate_remote_path`]
///   (`Invalid remote path`, nothing touched).
/// - `remote_base` is the connection's root folder. Where the checkout lands
///   is [`crate::remote::paths::checkout_target`]`(remote_base, remote_path,
///   local_root)`: the base is stripped from the front of `remote_path` when
///   it is a prefix, so `/mnt/user/media/Photos/2024` under the base
///   `/mnt/user/media` lands in `<local_root>/Photos/2024`, and a path equal
///   to the base lands in `<local_root>` itself.
/// - A requested path with a segment that cannot be a single local folder
///   name (`C:x`, a backslash) is refused with `Invalid local path`; nothing
///   is created.
/// - An empty `local_root` is refused with `Invalid local folder`.
/// - The walk is [`crate::remote::sftp_helpers::remote_walk_create`]: files are
///   not copied, dot-named and unsafe-named sub-folders are skipped, a tree
///   deeper than 50 levels fails with `Directory tree too deep (max 50
///   levels)`, and a failed read fails with the session's message. Folders
///   made before a failure stay.
pub async fn remote_checkout<S: RemoteSession>(
    session: &S,
    remote_base: &str,
    remote_path: &str,
    local_root: &Path,
) -> Result<Vec<PathBuf>, RemoteError> {
    check_remote_path(remote_path)?;
    if local_root.as_os_str().is_empty() {
        return Err(RemoteError::Refused("Invalid local folder".to_string()));
    }
    let Some(target) = checkout_target(remote_base, remote_path, local_root) else {
        return Err(RemoteError::Refused("Invalid local path".to_string()));
    };
    remote_walk_create(session, remote_path, &target).await
}
