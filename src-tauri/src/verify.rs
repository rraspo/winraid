//! Mirror verification: which files of a local watch folder are on the NAS,
//! and removing the local copies the user confirmed. Mirrors the
//! `remote:verify-clean` and `remote:verify-delete` handlers of
//! `electron/main.js`.

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::remote::path_guard::{is_within_base, resolve_lexically};
use crate::remote::RemoteSession;

/// `{ total, confirmed, notFound }` of a verification (the handler adds
/// `ok: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCleanReport {
    /// How many local files were checked.
    pub total: usize,
    /// Paths relative to the local folder, `/`-separated, whose NAS copy exists.
    pub confirmed: Vec<String>,
    /// Paths relative to the local folder, `/`-separated, with no NAS copy.
    pub not_found: Vec<String>,
}

/// Checks every file under `local_folder` against the NAS.
///
/// - The local folder is walked first, recursively, files only (folders are
///   not reported, dot-named files are included). A folder that cannot be
///   read fails with `Cannot read local folder: <reason>` before the session
///   is touched at all.
/// - Each file's NAS path is `<base>/<relative path>` with `/` separators,
///   where `<base>` is `remote_base` without its trailing slashes; an empty
///   base (a connection rooted at `/`) gives `/<relative path>`. Each file is
///   `stat`ed exactly once, nothing else is asked of the NAS.
/// - A file is confirmed when its `stat` succeeds (its size and date are not
///   compared); it is not found when the `stat` fails for any reason.
/// - `confirmed` and `not_found` hold the relative paths, each in the order
///   the files were walked; their lengths add up to `total`.
pub async fn verify_clean<S: RemoteSession>(
    session: &S,
    remote_base: &str,
    local_folder: &Path,
) -> Result<VerifyCleanReport, String> {
    let mut local_files = Vec::new();
    walk_local(local_folder, "", &mut local_files).map_err(|error| format!("Cannot read local folder: {error}"))?;

    let base = remote_base.trim_end_matches('/');
    let mut confirmed = Vec::new();
    let mut not_found = Vec::new();
    for relative in &local_files {
        match session.stat(&format!("{base}/{relative}")).await {
            Ok(_) => confirmed.push(relative.clone()),
            Err(_) => not_found.push(relative.clone()),
        }
    }
    Ok(VerifyCleanReport { total: local_files.len(), confirmed, not_found })
}

/// Every file under `folder` (a symlink is followed, as `stat` does), as
/// `/`-separated paths relative to the starting folder, depth first.
fn walk_local(folder: &Path, prefix: &str, files: &mut Vec<String>) -> std::io::Result<()> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        names.push(entry?.file_name());
    }
    names.sort();
    for name in names {
        let full = folder.join(&name);
        let relative = format!("{prefix}{}", name.to_string_lossy());
        if std::fs::metadata(&full)?.is_dir() {
            walk_local(&full, &format!("{relative}/"), files)?;
        } else {
            files.push(relative);
        }
    }
    Ok(())
}

/// One local file that could not be removed: `{ file, error }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyDeleteFailure {
    /// The relative path exactly as the caller gave it.
    pub file: String,
    pub error: String,
}

/// `{ deleted, errors }` of a deletion (the handler adds `ok: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyDeleteReport {
    pub deleted: usize,
    pub errors: Vec<VerifyDeleteFailure>,
}

/// Permanently deletes the files `rel_paths` (relative to `local_folder`) the
/// user confirmed after a verification.
///
/// Refused as a whole, with the message as the error and nothing deleted:
///
/// - an empty `local_folder`: `No local folder specified.`
/// - a filesystem root (`/`, and on Windows a drive such as `C:\` or `D:/`):
///   `Refusing to delete from a drive root.`
///
/// Otherwise each path is handled on its own and the call succeeds even when
/// some fail:
///
/// - The path is joined onto the folder and normalised lexically; one that
///   does not end up strictly inside the folder (`../x`, an empty path, a
///   path that climbs out and back) fails with `Path traversal blocked.` and
///   nothing is touched. A path that merely passes through `..` and stays
///   inside (`sub/../a.txt`) is that file. A leading `/` does not make a path
///   absolute: it is read relative to the folder, so a file elsewhere on the
///   disk can never be reached.
/// - A file is removed (`deleted` counts it). A path that is a folder is not
///   removed, a missing file or a refused delete fails with the OS reason;
///   each failure adds `{ file: <path as given>, error }` to `errors`, in
///   order.
pub fn verify_delete(local_folder: &str, rel_paths: &[String]) -> Result<VerifyDeleteReport, String> {
    if local_folder.is_empty() {
        return Err("No local folder specified.".to_string());
    }
    let folder = resolve_lexically(Path::new(local_folder)).ok_or_else(|| "Cannot resolve the local folder.".to_string())?;
    if folder.parent().is_none() {
        return Err("Refusing to delete from a drive root.".to_string());
    }

    let mut deleted = 0;
    let mut errors = Vec::new();
    for relative in rel_paths {
        let file = relative.clone();
        let target = inside_target(&folder, relative).filter(|target| is_within_base(&folder, target));
        let Some(target) = target else {
            errors.push(VerifyDeleteFailure { file, error: "Path traversal blocked.".to_string() });
            continue;
        };
        match std::fs::remove_file(&target) {
            Ok(()) => deleted += 1,
            Err(error) => errors.push(VerifyDeleteFailure { file, error: error.to_string() }),
        }
    }
    Ok(VerifyDeleteReport { deleted, errors })
}

/// `relative` joined onto `folder` and resolved lexically. A root or drive
/// prefix in `relative` is dropped, so the path is always read relative to
/// the folder and can never name a file elsewhere on the disk.
fn inside_target(folder: &Path, relative: &str) -> Option<PathBuf> {
    let mut joined = folder.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(name) => joined.push(name),
            Component::ParentDir => joined.push(".."),
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    resolve_lexically(&joined)
}
