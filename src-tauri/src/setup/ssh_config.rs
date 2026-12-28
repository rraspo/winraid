//! `ssh:scan-configs`: the OpenSSH client config as a list of connections the
//! user can start from. Mirrors `parseSshConfig` and the scan loop of
//! `electron/main.js`.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// One host found in an OpenSSH config, as the renderer receives it:
/// `{ host, port, username, keyPath, label }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigEntry {
    /// The `HostName`, or the `Host` token itself when there is none.
    pub host: String,
    /// The `Port` (22 unless set to a positive number).
    pub port: u16,
    /// The `User`, empty when there is none.
    pub username: String,
    /// The `IdentityFile`, empty when there is none. A leading `~` (and the
    /// one separator after it) becomes the home folder; anything else is
    /// kept as written.
    pub key_path: String,
    /// What the picker shows: `"<alias> → "` when the `Host` token differs
    /// from the host, then the host, then `":<port>"` when the port is not 22,
    /// then `"  (<user>)"` when there is a user. The arrow is U+2192 and the
    /// gap before the parenthesis is two spaces.
    pub label: String,
}

/// Parses the text of one OpenSSH config into entries, in file order.
///
/// Line rules:
///
/// - Lines are split on `\n` and trimmed (so `\r\n` files work); blank lines
///   and lines starting with `#` are skipped; a line with no whitespace in it
///   is skipped (so `Host=nas` and `Port=22` are not options). The key is the
///   text before the first whitespace, compared case-insensitively; the value
///   is the rest, trimmed (quotes are not removed).
/// - `Host` starts a new group with one entry per token of its value
///   (split on whitespace), in order. A token containing `*` or `?` is
///   dropped, so `Host *` makes an empty group that swallows the options
///   below it. Each entry starts as `{ host: <token>, port: 22, username: "",
///   keyPath: "" }`.
/// - `HostName`, `Port`, `User` and `IdentityFile` apply to every entry of the
///   current group; a repeated option replaces the earlier one. Options
///   before any `Host` line apply to nothing. `Port` is read like JavaScript's
///   `parseInt(value, 10)`: leading digits count (`2222abc` is 2222) and a
///   value with no leading digits or equal to 0 means 22.
/// - Every other keyword is ignored, `Include` and `Match` included: no
///   other file is ever read.
/// - Entries whose host is empty or contains `*` (a `HostName *.example`) are
///   dropped at the end.
///
/// `home` is where `~` in an `IdentityFile` points.
pub fn parse_ssh_config(content: &str, home: &Path) -> Vec<SshConfigEntry> {
    let _ = (content, home);
    todo!("setup::ssh_config::parse_ssh_config")
}

/// The config files the scan looks at, in order: `<home>/.ssh/config`, then,
/// when `username` is known, one per WSL distribution `Ubuntu`,
/// `Ubuntu-22.04`, `Ubuntu-24.04` and `Debian`, written exactly as
/// `\\wsl.localhost\<distro>\home\<username>\.ssh\config`.
pub fn ssh_config_candidates(home: &Path, username: Option<&str>) -> Vec<PathBuf> {
    let _ = (home, username);
    todo!("setup::ssh_config::ssh_config_candidates")
}

/// Reads each candidate in order and returns their entries in order, the
/// first of a `<host>:<port>:<username>` combination winning and later
/// duplicates (in the same or another file) dropped.
///
/// A candidate that does not exist, is a folder, cannot be read or is
/// otherwise unusable is skipped without a word and never stops the scan.
/// File content is read as UTF-8 with invalid bytes replaced, so a stray byte
/// in a comment costs nothing.
pub fn scan_config_files(candidates: &[PathBuf], home: &Path) -> Vec<SshConfigEntry> {
    let _ = (candidates, home);
    todo!("setup::ssh_config::scan_config_files")
}
