//! Remote (POSIX) path shaping the handlers in `electron/main.js` do inline:
//! trimming a root, splitting a path into folder and name, joining a name on,
//! mapping a remote folder onto a local checkout, and telling a rename from a
//! move for the activity feed.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// `path.replace(/\/+$/, '') || '/'`: drops every trailing `/`, and a path
/// made only of slashes (or the empty string) becomes `/`.
pub fn trim_trailing_slashes(path: &str) -> String {
    match path.trim_end_matches('/') {
        "" => "/".to_string(),
        trimmed => trimmed.to_string(),
    }
}

/// The folder part of a remote path, as the handlers compute it for the
/// activity feed: `path.slice(0, path.lastIndexOf('/')) || '/'`. `/a` gives
/// `/`, `/a/b` gives `/a`, `/a/b/` gives `/a/b`.
pub fn parent_dir(path: &str) -> String {
    let parent = match path.rfind('/') {
        Some(index) => &path[..index],
        // lastIndexOf -1 makes slice(0, -1) drop the last character.
        None => path.char_indices().last().map_or("", |(index, _)| &path[..index]),
    };
    if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    }
}

/// The last segment of a remote path: `path.split('/').pop()`. `/a/b.jpg`
/// gives `b.jpg`; a path ending in `/` gives the empty string.
pub fn base_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or("").to_string()
}

/// `name` joined onto the remote folder `dir` with exactly one `/` between
/// them, as `posix.join(dir, name)` does for a single safe segment:
/// `("/", "x")` gives `/x`, `("/a/", "x")` gives `/a/x`. No `.` or `..`
/// resolution: callers only join names they have already checked.
pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Where `remote:checkout` recreates `remote_path` under `local_root`.
///
/// The connection root `remote_base` (trailing slashes ignored) is stripped
/// when `remote_path` starts with it, otherwise only the leading slashes are;
/// the rest is split on `/`, empty segments dropped, and joined onto
/// `local_root`. A path equal to the base maps to `local_root` itself.
///
/// Returns `None` when any remaining segment fails
/// [`crate::remote::path_guard::is_safe_local_segment`], so a remote name can
/// never steer the checkout outside `local_root`.
pub fn checkout_target(remote_base: &str, remote_path: &str, local_root: &Path) -> Option<PathBuf> {
    let base = remote_base.trim_end_matches('/');
    let rest = match remote_path.strip_prefix(base) {
        Some(rest) => rest,
        None => remote_path,
    };
    let mut target = local_root.to_path_buf();
    for segment in rest.split('/').filter(|segment| !segment.is_empty()) {
        if !crate::remote::path_guard::is_safe_local_segment(segment) {
            return None;
        }
        target.push(segment);
    }
    Some(target)
}

/// What a successful `remote:move` reports to the activity feed: a rename
/// when source and destination share a folder, a move otherwise. Serialises
/// to the JS payloads `{ oldName, newName, dir }` and `{ name, srcDir, dstDir }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MoveActivity {
    #[serde(rename_all = "camelCase")]
    Rename { old_name: String, new_name: String, dir: String },
    #[serde(rename_all = "camelCase")]
    Move { name: String, src_dir: String, dst_dir: String },
}

/// Classifies a completed move from `src_path` to `dst_path` with
/// [`parent_dir`] and [`base_name`], as the `remote:move` handler does.
pub fn classify_move(src_path: &str, dst_path: &str) -> MoveActivity {
    let src_dir = parent_dir(src_path);
    let dst_dir = parent_dir(dst_path);
    if src_dir == dst_dir {
        MoveActivity::Rename { old_name: base_name(src_path), new_name: base_name(dst_path), dir: src_dir }
    } else {
        MoveActivity::Move { name: base_name(src_path), src_dir, dst_dir }
    }
}
