//! `ssh:scan-configs`: the OpenSSH client config as a list of connections the
//! user can start from. Mirrors `parseSshConfig` and the scan loop of
//! `electron/main.js`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::remote::listing::parse_int_prefix;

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
    // One group per `Host` line: an entry per non-wildcard token, with the
    // alias it was written as kept for the label.
    let mut entries: Vec<(String, SshConfigEntry)> = Vec::new();
    let mut group: Vec<(String, SshConfigEntry)> = Vec::new();

    for line in content.split('\n') {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(split_at) = line.find(char::is_whitespace) else {
            continue;
        };
        let keyword = line[..split_at].to_lowercase();
        let value = line[split_at..].trim();

        if keyword == "host" {
            entries.append(&mut group);
            for token in value.split_whitespace().filter(|token| !token.contains(['*', '?'])) {
                let blank = SshConfigEntry {
                    host: token.to_string(),
                    port: 22,
                    username: String::new(),
                    key_path: String::new(),
                    label: String::new(),
                };
                group.push((token.to_string(), blank));
            }
        } else {
            for (_, entry) in &mut group {
                match keyword.as_str() {
                    "hostname" => entry.host = value.to_string(),
                    "port" => entry.port = port_of(value),
                    "user" => entry.username = value.to_string(),
                    "identityfile" => entry.key_path = identity_path(value, home),
                    _ => {}
                }
            }
        }
    }
    entries.append(&mut group);

    entries
        .into_iter()
        .filter(|(_, entry)| !entry.host.is_empty() && !entry.host.contains('*'))
        .map(|(alias, mut entry)| {
            entry.label = label_of(&alias, &entry);
            entry
        })
        .collect()
}

/// `parseInt(value, 10) || 22`, kept to what a TCP port can be.
fn port_of(value: &str) -> u16 {
    parse_int_prefix(value).and_then(|port| u16::try_from(port).ok()).filter(|port| *port != 0).unwrap_or(22)
}

/// A leading `~` (and the one separator after it) becomes the home folder.
fn identity_path(value: &str, home: &Path) -> String {
    match value.strip_prefix('~') {
        Some(rest) => home.join(rest.strip_prefix(['/', '\\']).unwrap_or(rest)).to_string_lossy().into_owned(),
        None => value.to_string(),
    }
}

fn label_of(alias: &str, entry: &SshConfigEntry) -> String {
    let mut label = String::new();
    if alias != entry.host {
        label.push_str(alias);
        label.push_str(" \u{2192} ");
    }
    label.push_str(&entry.host);
    if entry.port != 22 {
        label.push_str(&format!(":{}", entry.port));
    }
    if !entry.username.is_empty() {
        label.push_str(&format!("  ({})", entry.username));
    }
    label
}

/// The config files the scan looks at, in order: `<home>/.ssh/config`, then,
/// when `username` is known, one per WSL distribution `Ubuntu`,
/// `Ubuntu-22.04`, `Ubuntu-24.04` and `Debian`, written exactly as
/// `\\wsl.localhost\<distro>\home\<username>\.ssh\config`.
pub fn ssh_config_candidates(home: &Path, username: Option<&str>) -> Vec<PathBuf> {
    let mut candidates = vec![home.join(".ssh").join("config")];
    if let Some(username) = username {
        for distro in ["Ubuntu", "Ubuntu-22.04", "Ubuntu-24.04", "Debian"] {
            candidates.push(PathBuf::from(format!(r"\\wsl.localhost\{distro}\home\{username}\.ssh\config")));
        }
    }
    candidates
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
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for candidate in candidates {
        let Ok(bytes) = std::fs::read(candidate) else {
            continue;
        };
        for entry in parse_ssh_config(&String::from_utf8_lossy(&bytes), home) {
            if seen.insert(format!("{}:{}:{}", entry.host, entry.port, entry.username)) {
                results.push(entry);
            }
        }
    }
    results
}
