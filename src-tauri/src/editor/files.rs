//! Reading and writing one remote file for the editors.

use crate::remote::{RemoteError, RemoteSession};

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
    let _ = (session, path);
    todo!("editor::files::read_text_file")
}

/// `remote:write-file`: replaces the file's content with `content` encoded as
/// UTF-8, in place (one write to `path` itself, no temp file). The file is
/// created when it does not exist; its folder must exist. An empty `content`
/// empties the file. Fails with the session's message on error (a missing
/// folder is `No such file`; nothing is created then).
pub async fn write_text_file<S: RemoteSession>(session: &S, path: &str, content: &str) -> Result<(), RemoteError> {
    let _ = (session, path, content);
    todo!("editor::files::write_text_file")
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
/// the fallback: `path` is unlinked and the rename tried once more. On any
/// failure the temp file is unlinked (best effort, its own failure ignored)
/// and the failing step's message is returned: a failed temp write returns
/// the write's message; a failed unlink of `path` returns the unlink's
/// message and leaves `path` as it was; a failed second rename returns that
/// rename's message. On success no temp file is left behind and `path` holds
/// exactly `data`.
pub async fn write_binary_file<S: RemoteSession>(
    session: &S,
    path: &str,
    data: &[u8],
    atomic: bool,
) -> Result<(), RemoteError> {
    let _ = (session, path, data, atomic);
    todo!("editor::files::write_binary_file")
}
