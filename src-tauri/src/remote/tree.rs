//! The whole-tree walk behind `remote:tree`: one `find` over SSH exec,
//! parsed into a map of folder path to sorted children. Mirrors
//! `electron/remote-tree-cmd.js` and the `remote:tree` handler.

use std::collections::BTreeMap;

use serde::Serialize;

use super::listing::RemoteEntry;
use super::shell_quote::ShellQuoteError;
use super::{RemoteError, RemoteSession};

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
    let _ = root_path;
    unimplemented!()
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
    let _ = (root_path, stdout);
    unimplemented!()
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
    let _ = (session, root_path);
    unimplemented!()
}
