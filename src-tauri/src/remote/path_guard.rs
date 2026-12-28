//! Local-path containment checks: where the app may write or delete on this
//! computer. Mirrors `electron/path-guard.js`, plus the single-segment check
//! a remote name must pass before it is joined onto a local path.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// True when `file_path` lands strictly inside `base` once both are
/// normalised, as `isWithinBase(base, filePath)` decides.
///
/// - Lexical only: `.` and `..` are resolved textually, symlinks are not
///   followed and the filesystem is never touched.
/// - A relative path is resolved against the current directory first, as
///   Node's `path.resolve` does.
/// - Separators are the platform's (`\` and `/` on Windows, `/` elsewhere), so
///   a `..` written with either separator on Windows counts as a traversal.
/// - The comparison is component-wise and case-sensitive, so a sibling whose
///   name merely starts with the base (`watched-evil` beside `watched`) is
///   outside, and a differently normalised Unicode spelling of the base is
///   outside too (fail closed).
/// - `base` itself is not inside `base`; a base that is a filesystem root
///   admits nothing.
/// - An empty `base` or `file_path`, or one containing a NUL character, is
///   never inside anything.
pub fn is_within_base(base: &Path, file_path: &Path) -> bool {
    if is_unusable(base) || is_unusable(file_path) {
        return false;
    }
    let (Some(base_parts), Some(file_parts)) = (resolved_parts(base), resolved_parts(file_path)) else {
        return false;
    };
    let base_has_name = base_parts.iter().any(|(is_name, _)| *is_name);
    base_has_name && file_parts.len() > base_parts.len() && file_parts[..base_parts.len()] == base_parts[..]
}

/// `path.resolve(path)`: absolute against the current directory, `.` and `..`
/// collapsed lexically. `None` when the current directory is unknown.
pub(crate) fn resolve_lexically(path: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for (_, part) in resolved_parts(path)? {
        resolved.push(part);
    }
    Some(resolved)
}

fn is_unusable(path: &Path) -> bool {
    path.as_os_str().is_empty() || path.as_os_str().to_string_lossy().contains('\0')
}

/// The path made absolute against the current directory and resolved
/// lexically, as `(is a name, text)` per component: the prefix and root
/// first, then one entry per name. `..` never climbs above the root.
fn resolved_parts(path: &Path) -> Option<Vec<(bool, OsString)>> {
    let absolute: PathBuf =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().ok()?.join(path) };
    let mut parts: Vec<(bool, OsString)> = Vec::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => parts.push((false, component.as_os_str().to_os_string())),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some((true, _))) {
                    parts.pop();
                }
            }
            Component::Normal(name) => parts.push((true, name.to_os_string())),
        }
    }
    Some(parts)
}

/// True when `name` can be used as exactly one component of a local path on
/// any platform the app runs on: non-empty, at most 255 characters, not `.`
/// or `..`, and free of `/`, `\`, `:` and control characters (U+0000 to
/// U+001F and U+007F).
///
/// Remote names come from the NAS, where `a\..\..\x` or `C:x` is a perfectly
/// legal file name; joined as is onto a Windows path they would climb out of
/// the destination. Every remote name is checked with this before it becomes
/// part of a local path (checkout, downloads).
pub fn is_safe_local_segment(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 255
        && name != "."
        && name != ".."
        && !name.chars().any(|character| matches!(character, '/' | '\\' | ':') || character.is_ascii_control())
}
