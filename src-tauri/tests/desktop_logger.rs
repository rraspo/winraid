//! Acceptance tests for the clock and the log file: folder, LOCAL-date file
//! names and rollover, line format, `log:tail` parsing, clearing and an
//! unwritable folder. `electron/logger.js` has no vitest suite; these pin its
//! behaviour and the `log:tail` handler in `electron/main.js`, except the
//! file date, which follows the local calendar instead of UTC.

mod desktop_common;

use std::fs;

use serde_json::json;
use winraid_lib::desktop::clock::Clock;
use winraid_lib::desktop::logger::{
    format_log_line, log_file_name, logs_dir, parse_tail, tail_file, LogEntry, LogError, LogLevel, Logger, TailLine,
};

use desktop_common::*;

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

#[test]
fn an_evening_in_a_zone_west_of_utc_is_still_the_previous_local_day() {
    let parts = moment(EVENING_CST_MS, CST).local();
    assert_eq!((parts.year, parts.month, parts.day), (2026, 12, 4));
    assert_eq!((parts.hour, parts.minute, parts.second), (20, 32, 0));
}

#[test]
fn local_date_and_time_are_zero_padded() {
    let at = moment(AFTER_LOCAL_MIDNIGHT_CST_MS, CST);
    assert_eq!(at.local_date(), "2026-12-05");
    assert_eq!(at.local_time(), "00:00:01");
}

#[test]
fn a_half_hour_offset_east_of_utc_crosses_midnight_on_its_own_schedule() {
    assert_eq!(moment(LATE_EVENING_IST_MS, IST).local_date(), "2026-12-04");
    assert_eq!(moment(LATE_EVENING_IST_MS, IST).local_time(), "23:30:00");
    assert_eq!(moment(AFTER_LOCAL_MIDNIGHT_IST_MS, IST).local_date(), "2026-12-05");
    assert_eq!(moment(AFTER_LOCAL_MIDNIGHT_IST_MS, IST).local_time(), "00:00:01");
}

#[test]
fn instants_before_1970_resolve_to_the_right_calendar_day() {
    let at = moment(-1000, 0);
    assert_eq!(at.local_date(), "1969-12-31");
    assert_eq!(at.local_time(), "23:59:59");
}

#[test]
fn a_tail_time_resolves_on_todays_local_date_in_the_local_zone() {
    // 08:15:30 CST on 2026-12-04 is 14:15:30Z.
    let today = moment(EVENING_CST_MS, CST);
    assert_eq!(today.at_local_time("08:15:30"), Some(1_796_393_730_000));
}

#[test]
fn a_malformed_tail_time_resolves_to_nothing() {
    let today = moment(EVENING_CST_MS, CST);
    for bad in ["8:15:30", "25:00:00", "12:60:00", "aa:bb:cc", "", "12:00"] {
        assert_eq!(today.at_local_time(bad), None, "{bad:?}");
    }
}

// ---------------------------------------------------------------------------
// Names and format
// ---------------------------------------------------------------------------

#[test]
fn logs_live_in_the_logs_folder_under_user_data() {
    let user_data = std::path::Path::new("C:\\Users\\someone\\AppData\\Roaming\\WinRaid");
    assert_eq!(logs_dir(user_data), user_data.join("logs"));
}

#[test]
fn the_file_is_named_by_the_local_date_not_the_utc_date() {
    // 20:32 CST on 2026-12-04 is already 2026-12-05 in UTC.
    assert_eq!(log_file_name(&moment(EVENING_CST_MS, CST)), "2026-12-04.log");
}

#[test]
fn the_file_name_follows_the_local_date_east_of_utc_too() {
    // 00:00:01 IST on 2026-12-05 is still 2026-12-04 in UTC.
    assert_eq!(log_file_name(&moment(AFTER_LOCAL_MIDNIGHT_IST_MS, IST)), "2026-12-05.log");
}

#[test]
fn a_line_carries_local_time_and_a_five_character_level() {
    let at = moment(EVENING_CST_MS, CST);
    assert_eq!(format_log_line(&at, LogLevel::Info, "Done: a.mkv"), "[20:32:00] [INFO ] Done: a.mkv\n");
    assert_eq!(format_log_line(&at, LogLevel::Warn, "slow"), "[20:32:00] [WARN ] slow\n");
    assert_eq!(format_log_line(&at, LogLevel::Error, "boom"), "[20:32:00] [ERROR] boom\n");
}

#[test]
fn a_message_is_written_verbatim_without_redaction_or_flattening() {
    // logger.js neither redacts nor flattens: callers never pass secrets, and
    // only renderer entries are flattened (renderer_log).
    let at = moment(EVENING_CST_MS, CST);
    assert_eq!(
        format_log_line(&at, LogLevel::Error, "line one\nline two password=hunter2"),
        "[20:32:00] [ERROR] line one\nline two password=hunter2\n"
    );
}

#[test]
fn levels_name_themselves_and_parse_only_the_three_known_names() {
    assert_eq!(LogLevel::Info.as_str(), "info");
    assert_eq!(LogLevel::Warn.as_str(), "warn");
    assert_eq!(LogLevel::Error.as_str(), "error");
    assert_eq!(LogLevel::parse("warn"), Some(LogLevel::Warn));
    assert_eq!(LogLevel::parse("fatal"), None);
    assert_eq!(LogLevel::parse("INFO"), None);
    assert_eq!(LogLevel::parse(""), None);
}

#[test]
fn the_log_entry_event_payload_has_the_electron_shape() {
    let entry = LogEntry { level: LogLevel::Warn, message: "m".into(), ts: 5 };
    assert_eq!(serde_json::to_value(&entry).unwrap(), json!({ "level": "warn", "message": "m", "ts": 5 }));
    let line = TailLine { level: "info".into(), message: "m".into(), ts: 0, key: "tail-0".into() };
    assert_eq!(
        serde_json::to_value(&line).unwrap(),
        json!({ "level": "info", "message": "m", "ts": 0, "key": "tail-0" })
    );
}

// ---------------------------------------------------------------------------
// The open log
// ---------------------------------------------------------------------------

#[test]
fn opening_creates_the_logs_folder_and_names_the_file_by_the_local_date() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(EVENING_CST_MS, CST);

    let logger = Logger::open(user_data.path(), clock.clone()).expect("log opens");

    let expected = user_data.path().join("logs").join("2026-12-04.log");
    assert_eq!(logger.path(), expected);
    assert!(user_data.path().join("logs").is_dir());
    assert!(!user_data.path().join("logs").join("2026-12-05.log").exists(), "no UTC-dated file");
}

#[test]
fn logging_appends_formatted_lines_and_returns_the_event_payload() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(EVENING_CST_MS, CST);
    let mut logger = Logger::open(user_data.path(), clock.clone()).unwrap();

    let entry = logger.log(LogLevel::Info, "first");
    clock.advance_ms(1000);
    logger.log(LogLevel::Error, "second");

    assert_eq!(entry, LogEntry { level: LogLevel::Info, message: "first".into(), ts: EVENING_CST_MS });
    assert_eq!(
        fs::read_to_string(logger.path()).unwrap(),
        "[20:32:00] [INFO ] first\n[20:32:01] [ERROR] second\n"
    );
}

#[test]
fn reopening_appends_to_the_days_file_instead_of_truncating_it() {
    let user_data = tempfile::tempdir().unwrap();
    let logs = user_data.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("2026-12-04.log"), "[19:00:00] [INFO ] earlier run\n").unwrap();

    let mut logger = Logger::open(user_data.path(), FixedClock::at(EVENING_CST_MS, CST)).unwrap();
    logger.log(LogLevel::Info, "this run");

    assert_eq!(
        fs::read_to_string(logs.join("2026-12-04.log")).unwrap(),
        "[19:00:00] [INFO ] earlier run\n[20:32:00] [INFO ] this run\n"
    );
}

#[test]
fn the_file_rolls_over_at_local_midnight() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(BEFORE_LOCAL_MIDNIGHT_CST_MS, CST);
    let mut logger = Logger::open(user_data.path(), clock.clone()).unwrap();
    logger.log(LogLevel::Info, "late");

    clock.set(AFTER_LOCAL_MIDNIGHT_CST_MS, CST);
    logger.log(LogLevel::Info, "early");

    let logs = user_data.path().join("logs");
    assert_eq!(fs::read_to_string(logs.join("2026-12-04.log")).unwrap(), "[23:59:59] [INFO ] late\n");
    assert_eq!(fs::read_to_string(logs.join("2026-12-05.log")).unwrap(), "[00:00:01] [INFO ] early\n");
    assert_eq!(logger.path(), logs.join("2026-12-05.log"), "log:get-path follows the rollover");
}

#[test]
fn the_file_does_not_roll_over_at_utc_midnight() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(BEFORE_UTC_MIDNIGHT_MS, CST);
    let mut logger = Logger::open(user_data.path(), clock.clone()).unwrap();
    logger.log(LogLevel::Info, "before");

    clock.set(AFTER_UTC_MIDNIGHT_MS, CST);
    logger.log(LogLevel::Info, "after");

    let logs = user_data.path().join("logs");
    assert_eq!(
        fs::read_to_string(logs.join("2026-12-04.log")).unwrap(),
        "[17:59:59] [INFO ] before\n[18:00:01] [INFO ] after\n"
    );
    assert!(!logs.join("2026-12-05.log").exists());
}

#[test]
fn clearing_truncates_the_file_and_keeps_appending() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(EVENING_CST_MS, CST);
    let mut logger = Logger::open(user_data.path(), clock.clone()).unwrap();
    logger.log(LogLevel::Info, "old");

    logger.clear().expect("clear succeeds");
    assert_eq!(fs::read_to_string(logger.path()).unwrap(), "");

    logger.log(LogLevel::Warn, "new");
    assert_eq!(fs::read_to_string(logger.path()).unwrap(), "[20:32:00] [WARN ] new\n");
}

#[test]
fn an_unwritable_logs_folder_fails_to_open_without_panicking() {
    // A file where the logs folder should be: the folder cannot be created.
    let user_data = tempfile::tempdir().unwrap();
    fs::write(user_data.path().join("logs"), "not a folder").unwrap();

    match Logger::open(user_data.path(), FixedClock::at(EVENING_CST_MS, CST)) {
        Err(LogError::Unavailable(reason)) => assert!(!reason.is_empty()),
        Err(other) => panic!("expected Unavailable, got {other:?}"),
        Ok(_) => panic!("a file in place of the logs folder must not open"),
    }
}

#[test]
fn a_multi_line_message_reads_back_as_a_matched_line_and_a_plain_continuation() {
    let user_data = tempfile::tempdir().unwrap();
    let clock = FixedClock::at(EVENING_CST_MS, CST);
    let mut logger = Logger::open(user_data.path(), clock.clone()).unwrap();
    logger.log(LogLevel::Error, "Failed: a.mkv\n  at frame 2");

    let lines = tail_file(&logger.path(), 300, &clock.now());
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].level, "error");
    assert_eq!(lines[0].message, "Failed: a.mkv");
    assert_eq!(lines[1], TailLine { level: "info".into(), message: "  at frame 2".into(), ts: 0, key: "tail-1".into() });
}

// ---------------------------------------------------------------------------
// log:tail
// ---------------------------------------------------------------------------

#[test]
fn a_tail_line_carries_the_lower_cased_level_and_todays_local_timestamp() {
    let today = moment(EVENING_CST_MS, CST);
    let lines = parse_tail("[08:15:30] [WARN ] Slow link\n", 300, &today);
    assert_eq!(
        lines,
        vec![TailLine {
            level: "warn".into(),
            message: "Slow link".into(),
            ts: 1_796_393_730_000,
            key: "tail-0-1796393730000".into(),
        }]
    );
}

#[test]
fn a_line_that_does_not_match_the_format_is_kept_as_info_with_no_time() {
    let today = moment(EVENING_CST_MS, CST);
    let lines = parse_tail("something else entirely\n", 300, &today);
    assert_eq!(
        lines,
        vec![TailLine { level: "info".into(), message: "something else entirely".into(), ts: 0, key: "tail-0".into() }]
    );
}

#[test]
fn the_tail_keeps_the_last_n_lines_and_indexes_within_them() {
    let today = moment(EVENING_CST_MS, CST);
    let content = "[01:00:00] [INFO ] a\n[02:00:00] [INFO ] b\nplain c\n";
    let lines = parse_tail(content, 2, &today);
    assert_eq!(lines.iter().map(|line| line.message.as_str()).collect::<Vec<_>>(), ["b", "plain c"]);
    assert!(lines[0].key.starts_with("tail-0-"));
    assert_eq!(lines[1].key, "tail-1");
}

#[test]
fn a_tail_of_zero_keeps_every_line_as_slice_minus_zero_does() {
    let today = moment(EVENING_CST_MS, CST);
    let content = "[01:00:00] [INFO ] a\n[02:00:00] [INFO ] b\n";
    assert_eq!(parse_tail(content, 0, &today).len(), 2);
}

#[test]
fn empty_lines_are_dropped_from_the_tail() {
    let today = moment(EVENING_CST_MS, CST);
    let lines = parse_tail("\n[01:00:00] [ERROR] a\n\n\n", 300, &today);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].level, "error");
    assert_eq!(lines[0].key, format!("tail-0-{}", lines[0].ts));
}

#[test]
fn tailing_a_missing_file_returns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let today = moment(EVENING_CST_MS, CST);
    assert!(tail_file(&dir.path().join("logs").join("2026-12-04.log"), 300, &today).is_empty());
}
