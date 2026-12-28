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
pub fn delete_local_file(trash: &dyn LocalTrash, path: &Path) -> LocalDelete {
    let reason = match trash.trash(path) {
        Ok(()) => return LocalDelete::Recycled,
        Err(reason) => reason,
    };
    match std::fs::remove_file(path) {
        Ok(()) => LocalDelete::Deleted { reason },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => LocalDelete::Deleted { reason },
        Err(error) => LocalDelete::Failed { error: error.to_string() },
    }
}

/// The real bin (the Windows shell's recycle operation).
pub struct SystemTrash;

impl LocalTrash for SystemTrash {
    #[cfg(windows)]
    fn trash(&self, path: &Path) -> Result<(), String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{
            SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
        };

        // The shell wants a list of paths ending in two NUL characters.
        let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
        from.extend([0, 0]);
        let flags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16;
        let mut operation = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            fFlags: flags,
            ..Default::default()
        };
        // SAFETY: `operation` and the buffer `from` points into outlive the call.
        let status = unsafe { SHFileOperationW(&mut operation) };
        if status != 0 {
            return Err(format!("the Recycle Bin refused the file (shell error {status:#x})"));
        }
        if operation.fAnyOperationsAborted.as_bool() {
            return Err("the Recycle Bin operation was aborted".to_string());
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn trash(&self, _path: &Path) -> Result<(), String> {
        Err("the Recycle Bin is only available on Windows".to_string())
    }
}
