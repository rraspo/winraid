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
    let scope = entry.get("scope")?.as_str().filter(|scope| !scope.is_empty())?;
    let message = entry.get("message")?.as_str().filter(|message| !message.is_empty())?;

    let details: Vec<String> = entry
        .get("details")
        .and_then(Value::as_object)
        .map(|details| {
            details
                .iter()
                .filter_map(|(key, value)| scalar_text(value).map(|text| format!("{key}={}", one_line(&text))))
                .collect()
        })
        .unwrap_or_default();
    let suffix = if details.is_empty() { String::new() } else { format!(" ({})", details.join(", ")) };

    let message: String = one_line(message).chars().take(MAX_RENDERER_MESSAGE).collect();
    let level = entry.get("level").and_then(Value::as_str).and_then(LogLevel::parse).unwrap_or(LogLevel::Error);
    Some(FormattedLog { level, message: format!("[{}] {message}{suffix}", one_line(scope)) })
}

/// `String(value)` for the detail types JavaScript keeps (string, number,
/// boolean); `None` for everything else.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => Some(match number.as_f64() {
            // JavaScript prints a whole float without a fraction (3.0 is "3").
            Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 1e21 => format!("{float:.0}"),
            _ => number.to_string(),
        }),
        _ => None,
    }
}

/// Replaces every run of `\r`/`\n` with one space.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_break = false;
    for character in text.chars() {
        if character == '\r' || character == '\n' {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
        } else {
            out.push(character);
            in_break = false;
        }
    }
    out
}
