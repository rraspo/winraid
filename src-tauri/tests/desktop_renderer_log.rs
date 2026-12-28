//! Acceptance tests for `log:write` entries, mirroring
//! `electron/renderer-log.test.js` case for case, plus unhappy paths.

use serde_json::json;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::desktop::renderer_log::{format_renderer_log, FormattedLog, MAX_RENDERER_MESSAGE};

// renderer-log.test.js: "formats a scoped renderer entry for the log file"
#[test]
fn formats_a_scoped_renderer_entry_for_the_log_file() {
    let entry = json!({
        "scope": "pdf-preview",
        "level": "error",
        "message": "boom",
        "details": { "name": "InvalidPDFException", "path": "/docs/a.pdf" }
    });
    assert_eq!(
        format_renderer_log(&entry),
        Some(FormattedLog {
            level: LogLevel::Error,
            message: "[pdf-preview] boom (name=InvalidPDFException, path=/docs/a.pdf)".into(),
        })
    );
}

// renderer-log.test.js: "rejects malformed entries instead of logging them"
#[test]
fn rejects_malformed_entries_instead_of_logging_them() {
    assert_eq!(format_renderer_log(&json!(null)), None);
    assert_eq!(format_renderer_log(&json!({ "scope": "x" })), None);
    assert_eq!(format_renderer_log(&json!({ "scope": 5, "message": "m" })), None);
}

#[test]
fn rejects_empty_scope_or_message_and_non_object_entries() {
    assert_eq!(format_renderer_log(&json!({ "scope": "", "message": "m" })), None);
    assert_eq!(format_renderer_log(&json!({ "scope": "s", "message": "" })), None);
    assert_eq!(format_renderer_log(&json!({ "scope": "s", "message": 7 })), None);
    assert_eq!(format_renderer_log(&json!("[s] m")), None);
    assert_eq!(format_renderer_log(&json!(["s", "m"])), None);
}

// renderer-log.test.js: "coerces unknown levels to error and bounds the length"
#[test]
fn coerces_unknown_levels_to_error_and_bounds_the_length() {
    let entry = format_renderer_log(&json!({ "scope": "s", "level": "fatal", "message": "x".repeat(5000) })).unwrap();
    assert_eq!(entry.level, LogLevel::Error);
    assert!(entry.message.chars().count() < 1100);
    assert_eq!(entry.message, format!("[s] {}", "x".repeat(MAX_RENDERER_MESSAGE)));
}

#[test]
fn keeps_the_known_levels_and_defaults_a_missing_level_to_error() {
    let level_of = |level: serde_json::Value| format_renderer_log(&json!({ "scope": "s", "level": level, "message": "m" })).unwrap().level;
    assert_eq!(level_of(json!("info")), LogLevel::Info);
    assert_eq!(level_of(json!("warn")), LogLevel::Warn);
    assert_eq!(level_of(json!("WARN")), LogLevel::Error);
    assert_eq!(level_of(json!(2)), LogLevel::Error);
    assert_eq!(format_renderer_log(&json!({ "scope": "s", "message": "m" })).unwrap().level, LogLevel::Error);
}

// renderer-log.test.js: "keeps only scalar details and strips newlines so one entry stays one line"
#[test]
fn keeps_only_scalar_details_and_strips_newlines_so_one_entry_stays_one_line() {
    let entry = format_renderer_log(&json!({
        "scope": "s",
        "message": "a\nb",
        "details": { "path": "/a\n/b", "nested": { "x": 1 } }
    }))
    .unwrap();
    assert!(!entry.message.contains('\n'));
    assert!(!entry.message.contains("nested"));
    assert_eq!(entry.message, "[s] a b (path=/a /b)");
}

#[test]
fn numbers_and_booleans_are_kept_while_null_and_arrays_are_dropped() {
    let entry = format_renderer_log(&json!({
        "scope": "s",
        "message": "m",
        "details": { "count": 3, "ok": false, "none": null, "list": [1, 2] }
    }))
    .unwrap();
    assert_eq!(entry.message, "[s] m (count=3, ok=false)");
}

#[test]
fn carriage_returns_in_scope_and_message_collapse_to_one_space_per_run() {
    let entry = format_renderer_log(&json!({ "scope": "a\r\nb", "message": "x\r\n\r\ny" })).unwrap();
    assert_eq!(entry.message, "[a b] x y");
}

#[test]
fn no_details_or_only_dropped_details_add_no_suffix() {
    assert_eq!(format_renderer_log(&json!({ "scope": "s", "message": "m", "details": {} })).unwrap().message, "[s] m");
    assert_eq!(
        format_renderer_log(&json!({ "scope": "s", "message": "m", "details": { "o": {} } })).unwrap().message,
        "[s] m"
    );
    assert_eq!(format_renderer_log(&json!({ "scope": "s", "message": "m", "details": null })).unwrap().message, "[s] m");
}
