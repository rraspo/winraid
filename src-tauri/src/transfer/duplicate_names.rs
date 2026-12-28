//! Duplicate-name resolution for the `renameDuplicates` connection setting,
//! from `electron/duplicate-names.js`. Rel paths use forward slashes.

use std::future::Future;

use super::errors::TransferError;

/// Most counters tried before giving up.
pub const MAX_DUPLICATE_ATTEMPTS: u32 = 1000;

/// Explorer-style duplicate name: `movie.mkv` becomes `movie (n).mkv`. The
/// counter goes before the extension (the last dot of the base name; a dot at
/// position 0 is a dotfile, not an extension: `.env` becomes `.env (1)`); only
/// the base name of a nested rel path changes (`a/b/c.txt` becomes
/// `a/b/c (2).txt`); `archive.tar.gz` becomes `archive.tar (1).gz`.
pub fn duplicate_name(rel_path: &str, counter: u32) -> String {
    let (folder, base) = match rel_path.rfind('/') {
        Some(slash) => rel_path.split_at(slash + 1),
        None => ("", rel_path),
    };
    // A dot at position 0 is a dotfile, not an extension.
    let (stem, extension) = match base.rfind('.') {
        Some(dot) if dot > 0 => base.split_at(dot),
        _ => (base, ""),
    };
    format!("{folder}{stem} ({counter}){extension}")
}

/// The first free `name (n).ext` of `rel_path`, counting up from 1 and asking
/// `exists` about each candidate; `rel_path` itself is assumed taken. After
/// [`MAX_DUPLICATE_ATTEMPTS`] taken candidates it fails with
/// `No free duplicate name for "<rel_path>" after 1000 attempts`.
pub async fn find_available_rel_path<Exists, Probe>(
    rel_path: &str,
    exists: Exists,
) -> Result<String, TransferError>
where
    Exists: Fn(String) -> Probe + Send,
    Probe: Future<Output = bool> + Send,
{
    for counter in 1..=MAX_DUPLICATE_ATTEMPTS {
        let candidate = duplicate_name(rel_path, counter);
        if !exists(candidate.clone()).await {
            return Ok(candidate);
        }
    }
    Err(TransferError::message(format!(
        "No free duplicate name for \"{rel_path}\" after {MAX_DUPLICATE_ATTEMPTS} attempts"
    )))
}
