//! Input checks shared with `electron/validation.js`.

use serde_json::Value;

/// True when `path` is a safe absolute POSIX remote path, exactly as
/// `validateRemotePath` decides: a string that starts with `/`, contains no
/// NUL byte and has no `..` segment. Dot-prefixed names (`..hidden`) are
/// allowed; whitespace is not trimmed. Any non-string value is rejected.
pub fn validate_remote_path(path: &Value) -> bool {
    match path.as_str() {
        Some(text) => text.starts_with('/') && !text.contains('\0') && !text.split('/').any(|segment| segment == ".."),
        None => false,
    }
}
