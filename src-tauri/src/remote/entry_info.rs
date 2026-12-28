//! Attributes of a single remote entry for the Properties dialog: permission
//! mode, owner, group, birth time and symlink detection. Mirrors
//! `electron/remote-entry-info.js` and the `remote:entry-info` handler.

use serde::Serialize;

use super::listing::parse_int_prefix;
use super::shell_quote::{sh_quote, ShellQuoteError};
use super::{check_remote_path, invalid_remote_path, RemoteError, RemoteSession};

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

/// `stat --printf '%a\t%U\t%G\t%W\t%F\n' -- <quoted path>`
/// (`entryInfoCommand`): stats the path itself, never following a symlink (no
/// `-L`). `--printf` is required: GNU stat expands backslash escapes only
/// there, so `-c` would print a literal backslash-t.
pub fn entry_info_command(remote_path: &str) -> Result<String, ShellQuoteError> {
    Ok(format!("stat --printf '%a\\t%U\\t%G\\t%W\\t%F\\n' -- {}", sh_quote(remote_path)?))
}

/// `readlink -- <quoted path>` (`readlinkCommand`): the immediate target, not
/// the fully resolved one (no `-f`).
pub fn readlink_command(remote_path: &str) -> Result<String, ShellQuoteError> {
    Ok(format!("readlink -- {}", sh_quote(remote_path)?))
}

/// Parses the first line of [`entry_info_command`]'s output
/// (`parseEntryInfoOutput`): five tab-separated fields, each trimmed. A birth
/// time of 0 or one that does not parse is `None`, otherwise seconds * 1000.
/// `is_symlink` when the type text contains `symbolic link`. Fewer than five
/// fields is `None`.
pub fn parse_entry_info_output(stdout: &str) -> Option<EntryInfo> {
    let line = stdout.split('\n').next().unwrap_or("");
    let fields: Vec<&str> = line.split('\t').map(str::trim).collect();
    if fields.len() < 5 {
        return None;
    }
    let created = match parse_int_prefix(fields[3]) {
        Some(0) | None => None,
        Some(seconds) => Some(seconds * 1000),
    };
    Some(EntryInfo {
        mode: fields[0].to_string(),
        owner: fields[1].to_string(),
        group: fields[2].to_string(),
        created,
        is_symlink: fields[4].contains("symbolic link"),
    })
}

/// A stat `%a` octal mode as an rwx triplet (`formatMode`): `"755"` gives
/// `rwxr-xr-x`. Three or four octal digits (whitespace trimmed); only the last
/// three count. Anything else is `None`.
pub fn format_mode(octal: &str) -> Option<String> {
    let digits = octal.trim();
    if !(digits.len() == 3 || digits.len() == 4) || !digits.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
        return None;
    }
    let mut text = String::with_capacity(9);
    for byte in digits[digits.len() - 3..].bytes() {
        let value = byte - b'0';
        text.push(if value & 4 != 0 { 'r' } else { '-' });
        text.push(if value & 2 != 0 { 'w' } else { '-' });
        text.push(if value & 1 != 0 { 'x' } else { '-' });
    }
    Some(text)
}

/// Reads one entry's attributes (`remote:entry-info`). A path failing
/// `validate_remote_path` or refused by the quoting is `Refused("Invalid remote
/// path")` with no session call. Unparseable stat output is `Refused("Could not
/// read entry attributes")`; an exec failure carries its message. For a
/// symlink, the first line of [`readlink_command`]'s output (trimmed) is the
/// target; a failed or blank readlink still reports the rest with a null
/// target.
pub async fn entry_info<S: RemoteSession>(session: &S, remote_path: &str) -> Result<EntryDetails, RemoteError> {
    check_remote_path(remote_path)?;
    let (Ok(stat_command), Ok(link_command)) = (entry_info_command(remote_path), readlink_command(remote_path)) else {
        return Err(invalid_remote_path());
    };
    let output = session.exec(&stat_command).await?;
    let info = parse_entry_info_output(&output.stdout)
        .ok_or_else(|| RemoteError::Refused("Could not read entry attributes".to_string()))?;
    let symlink_target = if info.is_symlink {
        match session.exec(&link_command).await {
            Ok(link) => Some(link.stdout.split('\n').next().unwrap_or("").trim().to_string()).filter(|target| !target.is_empty()),
            Err(_) => None,
        }
    } else {
        None
    };
    Ok(EntryDetails { info, symlink_target })
}
