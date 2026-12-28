//! The whole-tree walk behind `remote:tree`: one `find` over SSH exec,
//! parsed into a map of folder path to sorted children. Mirrors
//! `electron/remote-tree-cmd.js` and the `remote:tree` handler.

use std::collections::BTreeMap;

use serde::Serialize;

use super::listing::{compare_entries, parse_int_prefix, EntryType, RemoteEntry};
use super::paths::trim_trailing_slashes;
use super::shell_quote::{sh_quote, ShellQuoteError};
use super::trash::TRASH_DIR;
use super::{check_remote_path, invalid_remote_path, RemoteError, RemoteSession};

/// One `find` walk of `root_path` printing a tab-separated
/// `type\tsize\tmtime\trelative path` line per entry (`buildRemoteTreeCommand`).
///
/// The command starts `root=<quoted root, trailing slashes trimmed, "/" for
/// the root>; find <quoted root as given> -mindepth 1 -name '.winraid-trash'
/// -prune -o -not -path '*/@eaDir*' -not -name '#recycle' -not -name
/// '.@__thumb' -not -name '.*' -print | while IFS= read -r p; do ...` and
/// strips the prefix with `${p#"$root"/}` (quoted, so a root holding `*` or
/// `?` is a literal prefix, not a glob). The root reaches the shell only as
/// those two single-quoted literals: once every quoted span is removed, no
/// part of the path is left where `$()`, backticks, `;`, `|`, `&` or `$IFS`
/// could expand. The trash is pruned, so find never descends into it.
///
/// Fails on control characters in the path rather than emitting a command.
pub fn tree_command(root_path: &str) -> Result<String, ShellQuoteError> {
    let root = sh_quote(&trim_trailing_slashes(root_path))?;
    let walk_root = sh_quote(root_path)?;
    let trash = sh_quote(TRASH_DIR)?;
    Ok(format!(
        "root={root}; find {walk_root} -mindepth 1 -name {trash} -prune -o -not -path '*/@eaDir*' -not -name '#recycle' \
         -not -name '.@__thumb' -not -name '.*' -print \
         | while IFS= read -r p; do \
         t=$([ -d \"$p\" ] && echo d || echo f); \
         s=$(stat -c '%s' \"$p\" 2>/dev/null || echo 0); \
         m=$(stat -c '%Y' \"$p\" 2>/dev/null || echo 0); \
         rel=\"${{p#\"$root\"/}}\"; \
         printf '%s\\t%s\\t%s\\t%s\\n' \"$t\" \"$s\" \"$m\" \"$rel\"; \
         done"
    ))
}

/// Parses the tree command's output into `{ parentPath: [entries] }`, as the
/// `remote:tree` handler does.
///
/// Lines without three tabs, or with an empty relative path, are skipped. The
/// relative path's last segment is the name; its parent is `root` (trailing
/// slashes trimmed) joined with the parent segments, `/`-rooted when the root
/// is `/`. Each entry is `{ name, type, size, modified }` (`attrs: None`), with
/// `modified` = mtime seconds * 1000 (0 when unparseable). Each folder's list
/// is sorted directories first, then [`crate::remote::listing::compare_names`].
pub fn parse_tree_output(root_path: &str, stdout: &str) -> BTreeMap<String, Vec<RemoteEntry>> {
    let root = trim_trailing_slashes(root_path);
    let mut dir_map: BTreeMap<String, Vec<RemoteEntry>> = BTreeMap::new();
    for line in stdout.split('\n') {
        let mut fields = line.splitn(4, '\t');
        let (Some(type_text), Some(size_text), Some(mtime_text), Some(rel_path)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if rel_path.is_empty() {
            continue;
        }
        let (parent_rel, name) = match rel_path.rfind('/') {
            Some(index) => (&rel_path[..index], &rel_path[index + 1..]),
            None => ("", rel_path),
        };
        let parent = if parent_rel.is_empty() {
            root.clone()
        } else if root == "/" {
            format!("/{parent_rel}")
        } else {
            format!("{root}/{parent_rel}")
        };
        let size = parse_int_prefix(size_text).and_then(|value| u64::try_from(value).ok()).unwrap_or(0);
        let modified = parse_int_prefix(mtime_text).map_or(0, |seconds| seconds * 1000);
        dir_map.entry(parent).or_default().push(RemoteEntry {
            name: name.to_string(),
            entry_type: if type_text == "d" { EntryType::Dir } else { EntryType::File },
            size,
            modified,
            attrs: None,
        });
    }
    for entries in dir_map.values_mut() {
        entries.sort_by(compare_entries);
    }
    dir_map
}

/// `remote:tree`'s `{ partial, dirMap }` (the handler adds `ok: true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeOutcome {
    /// True when find exited non-zero (a permission-denied subfolder); what it
    /// printed is still returned.
    pub partial: bool,
    pub dir_map: BTreeMap<String, Vec<RemoteEntry>>,
    /// As [`crate::remote::listing::ListOutcome::exec_capable`]: `Some(true)`
    /// once the command ran, `Some(false)` when the channel failed.
    #[serde(skip)]
    pub exec_capable: Option<bool>,
}

/// Walks the tree under `root_path` (`remote:tree`). A path failing
/// `validate_remote_path`, or one [`tree_command`] refuses, is
/// `Refused("Invalid remote path")` with no session call. An exec failure
/// (no exec, refused, lost) fails with its message; a non-zero exit is a
/// partial success.
pub async fn remote_tree<S: RemoteSession>(session: &S, root_path: &str) -> Result<TreeOutcome, RemoteError> {
    check_remote_path(root_path)?;
    let command = tree_command(root_path).map_err(|_| invalid_remote_path())?;
    let output = session.exec(&command).await?;
    Ok(TreeOutcome {
        partial: output.code != 0,
        dir_map: parse_tree_output(root_path, &output.stdout),
        exec_capable: Some(true),
    })
}
