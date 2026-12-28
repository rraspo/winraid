//! Deleting a local source the app is removing on the user's behalf
//! (`electron/local-delete.js`): a `move` connection, or `mirror_clean`'s
//! copy-then-clean. It is never a delete the user asked for in the moment, so
//! it stays recoverable.

use std::path::Path;

/// The Recycle Bin.
pub trait LocalTrash: Send + Sync {
    /// Sends `path` to the bin; the error is the reason the bin refused.
    fn trash(&self, path: &Path) -> Result<(), String>;
}

/// What happened to the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalDelete {
    /// Gone, through the bin.
    Recycled,
    /// Gone, outright, because the bin refused (`reason` is its message) or
    /// the file was already gone.
    Deleted { reason: String },
    /// Still there: the outright delete failed too.
    Failed { error: String },
}

/// Sends the file to the bin first. When the bin refuses (a network drive, a
/// volume with the bin disabled) it deletes outright: a move connection
/// promises the local copy is gone after upload, so a refused bin must not
/// leave the file behind. An already-gone file counts as deleted either way
/// (a missing file at the outright delete is not a failure). Any other
/// outright failure is [`LocalDelete::Failed`] with its message.
pub fn delete_local_file(_trash: &dyn LocalTrash, _path: &Path) -> LocalDelete {
    todo!("delete_local_file")
}

/// The real bin (the Windows shell's recycle operation).
pub struct SystemTrash;

impl LocalTrash for SystemTrash {
    fn trash(&self, _path: &Path) -> Result<(), String> {
        todo!("SystemTrash::trash")
    }
}
