//! Local-path containment checks: where the app may write or delete on this
//! computer. Mirrors `electron/path-guard.js`, plus the single-segment check
//! a remote name must pass before it is joined onto a local path.

use std::path::Path;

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
    let _ = (base, file_path);
    unimplemented!()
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
    let _ = name;
    unimplemented!()
}
