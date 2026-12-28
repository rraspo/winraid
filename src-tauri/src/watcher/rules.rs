//! Which local files the watcher leaves alone, equal to
//! `electron/watch-rules.js`.

use std::path::{Component, Path};

use serde_json::Value;

/// Names the watcher never reports, judged on one path component alone:
/// dotfiles and dot-folders, and the `.tmp` / `.part` suffixes downloaders
/// and editors write while a file is incomplete. The suffix match is
/// case-sensitive (`movie.TMP` is not ignored).
///
/// Equal to `isIgnoredName` in `electron/watch-rules.js`.
pub fn is_ignored_name(name: &str) -> bool {
    name.starts_with('.') || name.ends_with(".tmp") || name.ends_with(".part")
}

/// Whether a path inside the watched folder is ignored: true when any
/// component of `path` below `root` is an ignored name, so everything under
/// a dot-folder is ignored too (chokidar never descends into an ignored
/// folder; a recursive OS watcher still reports inside it, so the hub must
/// judge every component).
///
/// The name of `root` itself is never judged: a watch folder called `.sync`
/// is watched normally. (The Electron build passes the root through the same
/// predicate, so a dot-named watch folder there is judged ignored.)
///
/// A `path` that is not under `root` is judged on its own components.
pub fn is_ignored_path(root: &Path, path: &Path) -> bool {
    let judged = path.strip_prefix(root).unwrap_or(path);
    judged.components().any(|component| match component {
        Component::Normal(name) => is_ignored_name(&name.to_string_lossy()),
        _ => false,
    })
}

/// A connection's extension filters, read from its config record
/// (`extensions` and `ignoredExtensions`, each a list of strings such as
/// `".mkv"`). Absent keys, `null` or non-list values read as empty lists;
/// non-string entries are skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionFilter {
    pub extensions: Vec<String>,
    pub ignored_extensions: Vec<String>,
}

impl ExtensionFilter {
    /// Reads the filters from a connection record as stored in `config.json`.
    pub fn from_connection(connection: &Value) -> ExtensionFilter {
        ExtensionFilter {
            extensions: string_list(connection.get("extensions")),
            ignored_extensions: string_list(connection.get("ignoredExtensions")),
        }
    }
}

/// Whether a connection's extension filters keep a detected file from being
/// queued. The file's extension (the text from the last `.` of its base
/// name, dot included; empty when the name has none) is lower-cased; the
/// lists are compared as stored. A non-empty `extensions` list is an allow
/// list; `ignored_extensions` is applied after it and blocks even an allowed
/// extension.
///
/// Equal to `isExtensionBlocked` in `electron/watch-rules.js` (Node's
/// `path.extname`: a leading dot of the base name is not an extension, so
/// `.bashrc` has the empty extension).
pub fn is_extension_blocked(path: &Path, filter: &ExtensionFilter) -> bool {
    let extension = node_extname(path).to_lowercase();
    if !filter.extensions.is_empty() && !filter.extensions.contains(&extension) {
        return true;
    }
    filter.ignored_extensions.contains(&extension)
}

/// Node's `path.extname` for a file path: from the last `.` of the base name,
/// unless that dot is the name's first character.
fn node_extname(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    match name.rfind('.') {
        Some(index) if index > 0 => name[index..].to_string(),
        _ => String::new(),
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}
