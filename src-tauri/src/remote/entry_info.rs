//! Attributes of a single remote entry for the Properties dialog: permission
//! mode, owner, group, birth time and symlink detection. Mirrors
//! `electron/remote-entry-info.js` and the `remote:entry-info` handler.

use serde::Serialize;

use super::shell_quote::ShellQuoteError;
use super::{RemoteError, RemoteSession};

/// What `stat` reports about one entry: `{ mode, owner, group, created,
/// isSymlink }`. `created` is milliseconds since the epoch, null when the
/// filesystem does not record a birth time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryInfo {
    pub mode: String,
    pub owner: String,
    pub group: String,
    pub created: Option<i64>,
    pub is_symlink: bool,
}

/// `remote:entry-info`'s payload: the [`EntryInfo`] keys plus
/// `symlinkTarget` (the handler adds `ok: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryDetails {
    #[serde(flatten)]
    pub info: EntryInfo,
    /// The link's immediate target; null for a non-link or when it could not
    /// be read.
    pub symlink_target: Option<String>,
}

/// `stat -c '%a\t%U\t%G\t%W\t%F' -- <quoted path>` (`entryInfoCommand`):
/// stats the path itself, never following a symlink (no `-L`).
pub fn entry_info_command(remote_path: &str) -> Result<String, ShellQuoteError> {
    let _ = remote_path;
    unimplemented!()
}

/// `readlink -- <quoted path>` (`readlinkCommand`): the immediate target, not
/// the fully resolved one (no `-f`).
pub fn readlink_command(remote_path: &str) -> Result<String, ShellQuoteError> {
    let _ = remote_path;
    unimplemented!()
}

/// Parses the first line of [`entry_info_command`]'s output
/// (`parseEntryInfoOutput`): five tab-separated fields, each trimmed. A birth
/// time of 0 or one that does not parse is `None`, otherwise seconds * 1000.
/// `is_symlink` when the type text contains `symbolic link`. Fewer than five
/// fields is `None`.
pub fn parse_entry_info_output(stdout: &str) -> Option<EntryInfo> {
    let _ = stdout;
    unimplemented!()
}

/// A stat `%a` octal mode as an rwx triplet (`formatMode`): `"755"` gives
/// `rwxr-xr-x`. Three or four octal digits (whitespace trimmed); only the last
/// three count. Anything else is `None`.
pub fn format_mode(octal: &str) -> Option<String> {
    let _ = octal;
    unimplemented!()
}

/// Reads one entry's attributes (`remote:entry-info`). A path failing
/// `validate_remote_path` or refused by the quoting is `Refused("Invalid remote
/// path")` with no session call. Unparseable stat output is `Refused("Could not
/// read entry attributes")`; an exec failure carries its message. For a
/// symlink, the first line of [`readlink_command`]'s output (trimmed) is the
/// target; a failed or blank readlink still reports the rest with a null
/// target.
pub async fn entry_info<S: RemoteSession>(session: &S, remote_path: &str) -> Result<EntryDetails, RemoteError> {
    let _ = (session, remote_path);
    unimplemented!()
}
