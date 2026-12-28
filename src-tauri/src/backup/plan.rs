//! Pure parts of the backup: request validation, local placement, the skip
//! rule and the payload shapes the renderer receives. No filesystem, no
//! network.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

/// The message for a destination outside the user's home (or missing).
pub const INVALID_DESTINATION: &str = "invalid destination";
/// The message for a missing connection id.
pub const CONNECTION_ID_REQUIRED: &str = "connectionId is required.";
/// The message for sources that are not a list of folders.
pub const INVALID_SOURCES: &str = "invalid sources";
/// The error recorded for a file whose local path would leave the
/// destination (or hold a name unsafe on Windows).
pub const OUTSIDE_DESTINATION: &str = "Path outside destination \u{2014} skipped.";
/// Whole seconds of difference tolerated between the local and the remote
/// modification time (servers and filesystems that round to 2 s).
pub const MTIME_TOLERANCE_SECS: u64 = 1;

/// A validated `backup:run` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRequest {
    /// Remote folders to pull, in order.
    pub sources: Vec<String>,
    /// The local folder they are mirrored into.
    pub local_dest: PathBuf,
    pub connection_id: String,
}

/// Validates the renderer's `{ sources, localDest, connectionId }`.
///
/// Checked in this order, each refusal being the message `backup:run`
/// returns as `{ ok: false, error }`:
///
/// 1. `localDest` must be a non-blank string naming a folder strictly inside
///    `home` ([`crate::remote::path_guard::is_within_base`]): the home folder
///    itself, a sibling of it, a relative path resolving elsewhere and
///    anything reached through `..` are refused with [`INVALID_DESTINATION`].
///    A broad path such as a drive root would make the per-file containment
///    check pass for everything.
/// 2. `connectionId` must be a non-empty string, else
///    [`CONNECTION_ID_REQUIRED`].
/// 3. `sources` must be an array of strings (an empty array is a valid run
///    that does nothing), else [`INVALID_SOURCES`]. Blank entries are kept
///    as given; the renderer filters them.
pub fn parse_backup_request(_config: &Value, _home: &Path) -> Result<BackupRequest, String> {
    todo!("validate destination, connection id and sources")
}

/// The folder a source is mirrored into under the destination: its last
/// non-empty `/`-separated segment, `backup` when there is none
/// (`/` or an empty string).
pub fn source_base_name(_source: &str) -> String {
    todo!("last non-empty segment, else `backup`")
}

/// Where `rel_path` (`<base>/<relative path>`, `/`-separated) lands under
/// `local_dest`: `local_dest` joined with each non-empty segment. Fails with
/// [`OUTSIDE_DESTINATION`] when any segment fails
/// [`crate::remote::path_guard::is_safe_local_segment`] (`..`, `.`, a
/// separator, a drive colon, a control character, an over-long name) or when
/// the result is not inside `local_dest` per
/// [`crate::remote::path_guard::is_within_base`].
pub fn local_path_for(_local_dest: &Path, _rel_path: &str) -> Result<PathBuf, String> {
    todo!("join the safe segments under the destination")
}

/// What the local copy of a file looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalFileState {
    pub size: u64,
    /// Modification time in whole seconds since the epoch, fractions dropped.
    pub mtime_secs: u64,
}

/// The incremental rule: true (skip the download) when a local copy exists,
/// its size equals the remote's, and either the remote reports no mtime (0)
/// or the whole-second mtimes differ by at most [`MTIME_TOLERANCE_SECS`].
/// No local copy means download.
pub fn is_up_to_date(_local: Option<LocalFileState>, _remote_size: u64, _remote_mtime_secs: u64) -> bool {
    todo!("size match and mtime within tolerance")
}

/// One thing that went wrong, as it appears in `stats.errors`: either a
/// source that could not be walked (`{ source, error }`) or a file
/// (`{ file, error }`); the key that does not apply is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackupError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub error: String,
}

/// The run's counters. Serialises to `{ files, skipped, bytes, totalBytes,
/// errors }`: files downloaded, files skipped as up to date, bytes of the
/// downloaded files as the remote listed them, the size of everything in
/// the destination folder once the run ends (0 until then), and the errors in
/// the order they happened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BackupStats {
    pub files: u64,
    pub skipped: u64,
    pub bytes: u64,
    #[serde(rename = "totalBytes")]
    pub total_bytes: u64,
    pub errors: Vec<BackupError>,
}

/// What happened to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Skipped,
    Done,
    Error,
}

/// One `backup:progress` event: `{ file, status, stats }` for a file (its
/// path relative to the destination, `<base>/<relative path>`), or
/// `{ file: null, stats }` for a source that could not be walked and for the
/// final event of the run (no `status` key). `stats` is a snapshot at the
/// moment of the event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupProgress {
    pub file: Option<String>,
    pub status: Option<FileStatus>,
    pub stats: BackupStats,
}

impl BackupProgress {
    /// The payload exactly as the renderer receives it.
    pub fn payload(&self) -> Value {
        todo!("{{ file, status?, stats }}")
    }
}

/// How `backup:run` ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// The run ended, completed or cancelled: `{ ok: true, stats }`.
    Finished(BackupStats),
    /// The run did not start: `{ ok: false, error }`.
    Refused(String),
}

impl BackupOutcome {
    /// The handler result.
    pub fn payload(&self) -> Value {
        todo!("{{ ok: true, stats }} / {{ ok: false, error }}")
    }
}
