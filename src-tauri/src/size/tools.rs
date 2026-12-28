//! Pluggable directory-sizing tools. Pure and network-free; mirrors
//! `electron/size-tools.js` plus the listing rules of `_readChildren` in
//! `electron/main.js`.
//!
//! `du` is the universal fallback. Faster drop-in tools are listed ahead of it
//! and used when detected. Parsing is strict: when a tool's output does not
//! parse to a clean size, [`parse_size_kb`] returns `None` and the caller
//! re-runs the query with `du`, so a fast tool can only speed things up.

use std::collections::HashSet;

use serde::Serialize;

use crate::remote::listing::EntryType;
use crate::remote::shell_quote::{sh_quote, ShellQuoteError};
use crate::remote::{DirItem, S_IFDIR, S_IFMT};

/// A tool that can size one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeTool {
    /// `diskus`: fast, prints a byte count, cannot stay on one filesystem.
    Diskus,
    /// `du`: present everywhere, prints kilobytes, stays on one filesystem
    /// with `-x`.
    Du,
}

/// Fastest first, `du` last as the guaranteed fallback (`SIZE_TOOLS`).
pub const SIZE_TOOLS: [SizeTool; 2] = [SizeTool::Diskus, SizeTool::Du];

impl SizeTool {
    /// The executable's name: `"diskus"` or `"du"`.
    pub fn name(self) -> &'static str {
        match self {
            SizeTool::Diskus => "diskus",
            SizeTool::Du => "du",
        }
    }
}

/// The highest-priority tool whose name is in `available`; `Du` when none of
/// the candidates is (`pickSizeTool`).
pub fn pick_size_tool(available: &HashSet<String>) -> SizeTool {
    SIZE_TOOLS.into_iter().find(|tool| available.contains(tool.name())).unwrap_or(SizeTool::Du)
}

/// The shell command that prints the recursive size of one path
/// (`sizeCommand`), the path quoted with
/// [`crate::remote::shell_quote::sh_quote`]:
///
/// - `Du`: `du -skx '<path>'`, kilobytes, `-x` keeping du on the filesystem
///   it starts on so a network mount below the path is not walked over the
///   wire.
/// - `Diskus`: `diskus -b '<path>'`, bytes.
///
/// A path holding a control character cannot be quoted and is refused.
pub fn size_command(tool: SizeTool, path: &str) -> Result<String, ShellQuoteError> {
    let quoted = sh_quote(path)?;
    Ok(match tool {
        SizeTool::Du => format!("du -skx {quoted}"),
        SizeTool::Diskus => format!("diskus -b {quoted}"),
    })
}

/// The command that lists the remote's mount table: `cat /proc/mounts`.
pub const MOUNTS_COMMAND: &str = "cat /proc/mounts";

/// Unique mount targets (field 2) of `/proc/mounts` output, in first-seen
/// order (`parseMounts`). Octal escapes (`\040` space, `\011` tab, `\012`
/// newline, `\134` backslash) are decoded. Blank lines and lines with no
/// second field are skipped.
pub fn parse_mounts(stdout: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    for line in stdout.lines() {
        let Some(raw_target) = line.split_whitespace().nth(1) else { continue };
        let target = decode_octal_escapes(raw_target);
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

/// Decodes the `\ooo` octal escapes `/proc/mounts` writes for characters that
/// would break its whitespace-separated fields.
fn decode_octal_escapes(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = bytes.get(index + 1..index + 4).filter(|digits| bytes[index] == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit)));
        match escape {
            Some(digits) => {
                let value = digits.iter().fold(0u32, |total, digit| total * 8 + u32::from(digit - b'0'));
                decoded.push((value & 0xff) as u8);
                index += 4;
            }
            None => {
                decoded.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// A path without trailing slashes; `/` for the root (and for an empty
/// string).
fn trim_slashes(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }
}

/// True when `path` itself is a mount target (`isMountPoint`). Trailing
/// slashes are ignored, and `/` stands for the root.
pub fn is_mount_point(path: &str, mounts: &[String]) -> bool {
    let wanted = trim_slashes(path);
    mounts.iter().any(|mount| trim_slashes(mount) == wanted)
}

/// The tool to size `path` with (`toolForPath`). `diskus` has no way to stay
/// on one filesystem, so a path with another filesystem (any mount other
/// than `/`) mounted *below* it is sized with `Du`. A sibling that merely
/// shares a name prefix (`/mn` against `/mnt/nas`) is not below the path.
/// `Du` stays `Du`.
pub fn tool_for_path(tool: SizeTool, path: &str, mounts: &[String]) -> SizeTool {
    if tool == SizeTool::Du {
        return SizeTool::Du;
    }
    let folder = trim_slashes(path);
    let prefix = if folder == "/" { "/".to_string() } else { format!("{folder}/") };
    let another_filesystem_below = mounts.iter().map(|mount| trim_slashes(mount)).any(|mount| mount != "/" && mount.starts_with(&prefix));
    if another_filesystem_below {
        SizeTool::Du
    } else {
        tool
    }
}

/// Parses a single-path size query to whole kilobytes, or `None` when the
/// output is not a clean size and the caller must fall back to `du`
/// (`parseSizeKb`).
///
/// - `Du`: the leading integer of the first line, tab or spaces separated
///   from the path (`"1024\t/mnt/data"`, busybox `"512   /mnt/data"`).
///   Anything else on the first line (an error message, an empty output) is
///   `None`.
/// - `Diskus`: the first line must be a pure byte count, thousands
///   separators allowed (`"1,048,576"`); the result is bytes / 1024 rounded
///   to the nearest kilobyte, halves up (512 B is 1 KB, 511 B is 0 KB).
///   Human-readable output (`"1.85 GB (1985 bytes)"`) is `None`.
pub fn parse_size_kb(tool: SizeTool, stdout: &str) -> Option<u64> {
    let first_line = stdout.lines().next()?.trim();
    match tool {
        SizeTool::Du => {
            let digits_end = first_line.find(|character: char| !character.is_ascii_digit()).unwrap_or(first_line.len());
            let (digits, rest) = first_line.split_at(digits_end);
            let separated = rest.is_empty() || rest.starts_with(char::is_whitespace);
            if digits.is_empty() || !separated {
                return None;
            }
            digits.parse().ok()
        }
        SizeTool::Diskus => {
            let digits: String = first_line.chars().filter(|character| *character != ',').collect();
            if digits.is_empty() || !digits.chars().all(|character| character.is_ascii_digit()) {
                return None;
            }
            digits.parse::<u64>().ok().map(bytes_to_kb)
        }
    }
}

/// Bytes as whole kilobytes, rounded to the nearest, halves up.
fn bytes_to_kb(bytes: u64) -> u64 {
    bytes.saturating_add(512) / 1024
}

/// The one-line probe that echoes the name of each candidate tool that
/// exists (`probeCommand`):
/// `command -v diskus >/dev/null 2>&1 && echo diskus; command -v du >/dev/null 2>&1 && echo du`
pub fn probe_command() -> String {
    SIZE_TOOLS
        .iter()
        .map(|tool| format!("command -v {name} >/dev/null 2>&1 && echo {name}", name = tool.name()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The set of tool names the probe printed, one per line, blanks dropped
/// (`parseProbe`).
pub fn parse_probe(stdout: &str) -> HashSet<String> {
    stdout.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

/// Names the scan skips: NAS metadata that inflates and clutters sizes.
/// Every name starting with `.` is skipped as well.
pub const IGNORED_NAMES: [&str; 3] = ["@eaDir", "#recycle", ".@__thumb"];

/// True for a name the scan skips: dot-names and [`IGNORED_NAMES`].
pub fn is_ignored_name(name: &str) -> bool {
    name.starts_with('.') || IGNORED_NAMES.contains(&name)
}

/// One immediate child of the scanned folder, as the listing reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    pub name: String,
    /// The parent path with trailing slashes removed, `/`, then the name:
    /// `/mnt/data/Docs`, and `/Docs` under the root.
    pub path: String,
    /// True only for a real directory (`st_mode` type bits `0o040000`).
    /// Symlinks (to files or folders), devices and everything else are files,
    /// so the renderer never tries to drill into something readdir cannot open.
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// The children of `dir_path` from an SFTP directory read (`_readChildren`):
/// ignored names dropped (see [`is_ignored_name`]), an entry with no name
/// dropped, a missing mode meaning "file", a missing size meaning 0, order
/// kept.
pub fn children_from_listing(dir_path: &str, items: &[DirItem]) -> Vec<Child> {
    let parent = dir_path.trim_end_matches('/');
    items
        .iter()
        .filter(|item| !item.filename.is_empty() && !is_ignored_name(&item.filename))
        .map(|item| Child {
            name: item.filename.clone(),
            path: format!("{parent}/{}", item.filename),
            is_dir: item.attrs.mode.is_some_and(|mode| mode & S_IFMT == S_IFDIR),
            size_bytes: item.attrs.size.unwrap_or(0),
        })
        .collect()
}

/// Why a legend entry carries no size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LevelStatus {
    /// Another filesystem is mounted here; it is not walked.
    Mount,
    /// Sizing failed or timed out.
    Failed,
}

/// One legend/chart entry of a `size:level` event. Serialises to
/// `{ name, path, type: "dir"|"file", sizeKb, status? }` with `status`
/// omitted when there is none; this is also what the size cache stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LevelEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: EntryType,
    #[serde(rename = "sizeKb")]
    pub size_kb: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<LevelStatus>,
}

/// The entry a listed child starts as (`levelEntry`): a directory is pending
/// at 0 KB, a file carries its size in whole kilobytes rounded to the
/// nearest, halves up (1536 B is 2 KB, 512 B is 1 KB), and a directory that
/// is a mount point (see [`is_mount_point`]) carries status `mount`. A file
/// whose path equals a mount target is still just a file.
pub fn level_entry(child: &Child, mounts: &[String]) -> LevelEntry {
    if child.is_dir {
        let status = is_mount_point(&child.path, mounts).then_some(LevelStatus::Mount);
        LevelEntry { name: child.name.clone(), path: child.path.clone(), entry_type: EntryType::Dir, size_kb: 0, status }
    } else {
        LevelEntry {
            name: child.name.clone(),
            path: child.path.clone(),
            entry_type: EntryType::File,
            size_kb: bytes_to_kb(child.size_bytes),
            status: None,
        }
    }
}

/// The entry for a directory that could not be sized: size 0 and status
/// `failed`.
pub fn failed_entry(child: &Child) -> LevelEntry {
    LevelEntry {
        name: child.name.clone(),
        path: child.path.clone(),
        entry_type: EntryType::Dir,
        size_kb: 0,
        status: Some(LevelStatus::Failed),
    }
}

/// The entry for a directory that was sized: `{ name, path, type: dir,
/// sizeKb }` with no status.
pub fn sized_entry(child: &Child, size_kb: u64) -> LevelEntry {
    LevelEntry { name: child.name.clone(), path: child.path.clone(), entry_type: EntryType::Dir, size_kb, status: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn octal_escapes_decode_and_anything_that_is_not_one_stays_as_written() {
        assert_eq!(decode_octal_escapes("/mnt/my\\040disk"), "/mnt/my disk");
        assert_eq!(decode_octal_escapes("/mnt/odd\\9name\\04"), "/mnt/odd\\9name\\04");
        assert_eq!(decode_octal_escapes("/mnt/trailing\\"), "/mnt/trailing\\");
    }

    #[test]
    fn a_size_that_does_not_fit_a_number_is_not_a_size() {
        assert_eq!(parse_size_kb(SizeTool::Du, "99999999999999999999999\t/x"), None);
        assert_eq!(parse_size_kb(SizeTool::Diskus, "99999999999999999999999"), None);
    }

    #[test]
    fn du_needs_a_separator_after_the_number() {
        assert_eq!(parse_size_kb(SizeTool::Du, "12abc"), None);
        assert_eq!(parse_size_kb(SizeTool::Du, "12"), Some(12));
    }
}
