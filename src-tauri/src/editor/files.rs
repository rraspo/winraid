//! Reading and writing one remote file for the editors.

use crate::remote::{check_remote_path, RemoteError, RemoteSession};

/// The largest file the text editor opens (`MAX_READ_BYTES`): 50 MiB. A file
/// of exactly this size opens.
pub const MAX_READ_BYTES: u64 = 50 * 1024 * 1024;

/// The largest payload a binary save accepts: 100 MiB. A payload of exactly
/// this size is accepted.
pub const MAX_WRITE_BYTES: usize = 100 * 1024 * 1024;

/// What `remote:read-file` hands the editor.
///
/// Order of work: the path is validated, then the file is `stat`ed, then (and
/// only when it is small enough) read whole.
///
/// - A reported size above [`MAX_READ_BYTES`] (a missing size counts as 0)
///   fails with `File too large for editor (<N> MB, max 50 MB)` where `<N>`
///   is the size in MiB rounded to the nearest whole number, halves up, so a
///   file one byte over the cap says `(50 MB, max 50 MB)`. The file is never
///   read.
/// - Content is decoded as UTF-8 with invalid sequences replaced by U+FFFD.
/// - A failed `stat` or read fails with the session's message (`No such file`,
///   `Permission denied`).
pub async fn read_text_file<S: RemoteSession>(session: &S, path: &str) -> Result<String, RemoteError> {
    check_remote_path(path)?;
    let size = session.stat(path).await?.size.unwrap_or(0);
    if size > MAX_READ_BYTES {
        let megabytes = (size + MEBIBYTE / 2) / MEBIBYTE;
        return Err(RemoteError::Refused(format!("File too large for editor ({megabytes} MB, max 50 MB)")));
    }
    let bytes = session.read_file(path).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

const MEBIBYTE: u64 = 1024 * 1024;

/// `remote:write-file`: replaces the file's content with `content` encoded as
/// UTF-8, in place (one write to `path` itself, no temp file). The file is
/// created when it does not exist; its folder must exist. An empty `content`
/// empties the file. Fails with the session's message on error (a missing
/// folder is `No such file`; nothing is created then).
pub async fn write_text_file<S: RemoteSession>(session: &S, path: &str, content: &str) -> Result<(), RemoteError> {
    check_remote_path(path)?;
    session.write_file(path, content.as_bytes()).await?;
    Ok(())
}

/// `remote:write-file-binary`: saves bytes (a cropped image, say).
///
/// Checks, in this order, before any session call: the path
/// (`Invalid remote path`), an empty payload (`Empty payload`), a payload over
/// [`MAX_WRITE_BYTES`] (`Payload too large (max 100 MB)`).
///
/// Not atomic: one write to `path` itself.
///
/// Atomic: the bytes are written to a temp file beside the target named
/// `<path>.winraid-tmp-<process id>-<unix time in ms>`, which is then renamed
/// over `path`. A server that refuses to rename onto an existing file gets
/// the fallback, which never leaves the original without a copy: `path` is
/// renamed aside to `<path>.winraid-old-<process id>-<unix time in ms>`, the
/// temp file is renamed into place and only then is the aside copy deleted.
/// When the second step fails the original is renamed back and the real
/// error is returned (with where the original is, should even that fail).
/// The temp file is unlinked (best effort) on every failure, and a stray
/// aside copy that cannot be deleted after a good save is left alone: the
/// save itself succeeded.
pub async fn write_binary_file<S: RemoteSession>(
    session: &S,
    path: &str,
    data: &[u8],
    atomic: bool,
) -> Result<(), RemoteError> {
    check_remote_path(path)?;
    if data.is_empty() {
        return Err(RemoteError::Refused("Empty payload".to_string()));
    }
    if data.len() > MAX_WRITE_BYTES {
        return Err(RemoteError::Refused("Payload too large (max 100 MB)".to_string()));
    }
    if !atomic {
        session.write_file(path, data).await?;
        return Ok(());
    }

    let suffix = format!("{}-{}", std::process::id(), unix_millis());
    let temp = format!("{path}.winraid-tmp-{suffix}");
    if let Err(error) = session.write_file(&temp, data).await {
        let _ = session.unlink(&temp).await;
        return Err(error.into());
    }
    let outcome = move_into_place(session, &temp, path, &format!("{path}.winraid-old-{suffix}")).await;
    if outcome.is_err() {
        let _ = session.unlink(&temp).await;
    }
    outcome
}

/// Puts `temp` at `path`, keeping a copy of whatever was there until the new
/// file is in place.
async fn move_into_place<S: RemoteSession>(
    session: &S,
    temp: &str,
    path: &str,
    aside: &str,
) -> Result<(), RemoteError> {
    if session.rename(temp, path).await.is_ok() {
        return Ok(());
    }
    session.rename(path, aside).await?;
    if let Err(error) = session.rename(temp, path).await {
        return Err(match session.rename(aside, path).await {
            Ok(()) => error.into(),
            Err(restore_error) => RemoteError::Refused(format!(
                "{}. The previous version could not be put back ({}) and is kept as {aside}",
                error.message, restore_error.message
            )),
        });
    }
    let _ = session.unlink(aside).await;
    Ok(())
}

fn unix_millis() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis())
}
