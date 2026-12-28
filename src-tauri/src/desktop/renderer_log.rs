//! Entries the renderer asks the backend to write to the log file
//! (`log:write`), mirroring `electron/renderer-log.js`. Only short scalar
//! facts are accepted and each entry is flattened to a single line.

use serde_json::Value;

use super::logger::LogLevel;

/// Longest message kept, in characters, before the details suffix.
pub const MAX_RENDERER_MESSAGE: usize = 1000;

/// A renderer entry ready for [`crate::desktop::logger::Logger::log`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedLog {
    pub level: LogLevel,
    pub message: String,
}

/// Mirrors `formatRendererLog(entry)`:
///
/// - `None` unless `entry` is an object whose `scope` is a non-empty string
///   and whose `message` is a non-empty string.
/// - `level` is kept when it is `"info"`, `"warn"` or `"error"`; anything
///   else (missing, unknown, not a string) becomes `error`.
/// - `details`, when an object, contributes `key=value` for each entry whose
///   value is a string, number or boolean, in the object's order; other
///   values (objects, arrays, null) are left out.
/// - Every run of `\r`/`\n` in the scope, the message and each detail value
///   is replaced by one space.
/// - The message is cut to [`MAX_RENDERER_MESSAGE`] characters.
/// - Result: `[<scope>] <message>` plus ` (<k=v>, <k=v>)` when any detail
///   was kept.
pub fn format_renderer_log(entry: &Value) -> Option<FormattedLog> {
    let _ = entry;
    unimplemented!()
}
