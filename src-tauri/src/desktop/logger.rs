//! The plain-text log, written where and how the Electron build writes it
//! (`electron/logger.js` and the `log:*` handlers in `electron/main.js`), so
//! support instructions ("open the logs folder, send today's file") hold for
//! both builds:
//!
//! - Folder: `<userData>/logs`, created on open if missing.
//! - One file per local calendar day, named `YYYY-MM-DD.log` from the LOCAL
//!   date. (The Electron build names it from the UTC date, so evening entries
//!   west of UTC land in tomorrow's file; this port uses the local date for
//!   both the name and the rollover.)
//! - Opened in append mode and kept open; when a line is logged on a later
//!   local date than the open file's, the file is closed and the new day's
//!   file opened before writing.
//! - Line format: `[HH:MM:SS] [LEVEL] message\n`, the time in local time and
//!   the level upper-cased and padded to five characters (`INFO `, `WARN `,
//!   `ERROR`). The message is written exactly as given: no redaction, and no
//!   flattening of newlines (only renderer entries are flattened, by
//!   [`crate::desktop::renderer_log`]).
//! - No size cap, rotation by size or retention: old day files stay.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use super::clock::{Clock, Moment};

/// A log level, as the renderer and the log file name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// `"info"`, `"warn"` or `"error"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }

    /// The level named by `name` (exactly `"info"`, `"warn"` or `"error"`),
    /// or `None` for anything else.
    pub fn parse(name: &str) -> Option<LogLevel> {
        match name {
            "info" => Some(LogLevel::Info),
            "warn" => Some(LogLevel::Warn),
            "error" => Some(LogLevel::Error),
            _ => None,
        }
    }
}

/// The `log:entry` event payload pushed to the renderer for every line:
/// `{ level, message, ts }`, `ts` in epoch milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub level: LogLevel,
    pub message: String,
    pub ts: i64,
}

/// One line as `log:tail` returns it: `{ level, message, ts, key }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TailLine {
    pub level: String,
    pub message: String,
    pub ts: i64,
    pub key: String,
}

/// Why the log could not be opened or cleared. Carries a readable reason;
/// never panics the app.
#[derive(Debug)]
pub enum LogError {
    /// The logs folder or today's file could not be created or opened.
    Unavailable(String),
    /// Clearing (truncating and reopening) today's file failed.
    Io(String),
}

/// `<user_data>/logs`. Pure: touches no file.
pub fn logs_dir(user_data: &Path) -> PathBuf {
    user_data.join("logs")
}

/// `YYYY-MM-DD.log` for the LOCAL date of `moment`.
pub fn log_file_name(moment: &Moment) -> String {
    format!("{}.log", moment.local_date())
}

/// One file line, newline included:
/// `[<local HH:MM:SS of moment>] [<LEVEL padded to 5>] <message>\n`.
pub fn format_log_line(moment: &Moment, level: LogLevel, message: &str) -> String {
    format!("[{}] [{:<5}] {}\n", moment.local_time(), level.as_str().to_ascii_uppercase(), message)
}

/// Matches `^\[(\d{2}:\d{2}:\d{2})] \[(\w+)\s*] (.+)$` (JavaScript semantics:
/// `\d` and `\w` are ASCII, `.` stops at `\r`, U+2028 and U+2029) and
/// returns the time, the level and the message.
fn match_tail_line(line: &str) -> Option<(&str, &str, &str)> {
    let rest = line.strip_prefix('[')?;
    let time = rest.get(..8)?;
    let time_shape = time.bytes().enumerate().all(|(index, byte)| match index {
        2 | 5 => byte == b':',
        _ => byte.is_ascii_digit(),
    });
    if !time_shape {
        return None;
    }
    let rest = rest[8..].strip_prefix("] [")?;
    let level_len = rest.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
    if level_len == 0 {
        return None;
    }
    let level = &rest[..level_len];
    let rest = rest[level_len..].trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let message = rest.strip_prefix("] ")?;
    if message.is_empty() || message.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((time, level, message))
}

/// Parses the last `n` non-empty lines of a log file's `content`, the way the
/// Electron `log:tail` handler does:
///
/// - Lines are split on `\n` and empty lines dropped; then the last `n` are
///   kept (`n == 0` keeps every line, as `slice(-0)` does).
/// - A line matching `^\[(\d{2}:\d{2}:\d{2})] \[(\w+)\s*] (.+)$` becomes
///   `{ level: <lower-cased level>, message, ts, key: "tail-<i>-<ts>" }`,
///   where `ts` is that time on `today`'s local date ([`Moment::at_local_time`])
///   and `i` is the line's index within the kept lines.
/// - Any other line (a continuation of a multi-line message, a foreign line)
///   becomes `{ level: "info", message: <the whole line>, ts: 0,
///   key: "tail-<i>" }`.
pub fn parse_tail(content: &str, n: usize, today: &Moment) -> Vec<TailLine> {
    let lines: Vec<&str> = content.split('\n').filter(|line| !line.is_empty()).collect();
    let kept = if n == 0 { &lines[..] } else { &lines[lines.len().saturating_sub(n)..] };
    kept.iter()
        .enumerate()
        .map(|(index, line)| {
            let matched = match_tail_line(line)
                .and_then(|(time, level, message)| today.at_local_time(time).map(|ts| (ts, level, message)));
            match matched {
                Some((ts, level, message)) => TailLine {
                    level: level.to_ascii_lowercase(),
                    message: message.to_string(),
                    ts,
                    key: format!("tail-{index}-{ts}"),
                },
                None => TailLine {
                    level: "info".to_string(),
                    message: (*line).to_string(),
                    ts: 0,
                    key: format!("tail-{index}"),
                },
            }
        })
        .collect()
}

/// [`parse_tail`] over the file at `path`; an empty list when the file is
/// missing or unreadable (never an error).
pub fn tail_file(path: &Path, n: usize, today: &Moment) -> Vec<TailLine> {
    match fs::read(path) {
        Ok(bytes) => parse_tail(&String::from_utf8_lossy(&bytes), n, today),
        Err(_) => Vec::new(),
    }
}

/// The open log: today's file in `<userData>/logs`.
pub struct Logger {
    dir: PathBuf,
    clock: Arc<dyn Clock>,
    path: PathBuf,
    /// The local date of the open file, `YYYY-MM-DD`.
    date: String,
    /// `None` after a rollover or a clear failed to reopen the file; the
    /// next line tries again.
    file: Option<File>,
}

fn open_append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

impl Logger {
    /// Creates `<user_data>/logs` if missing and opens the file for the
    /// clock's current local date in append mode (existing content is kept).
    /// Fails with [`LogError::Unavailable`] when the folder or file cannot be
    /// created or opened (a read-only location, a file where the folder
    /// should be).
    pub fn open(user_data: &Path, clock: Arc<dyn Clock>) -> Result<Logger, LogError> {
        let dir = logs_dir(user_data);
        fs::create_dir_all(&dir)
            .map_err(|error| LogError::Unavailable(format!("The logs folder {} could not be created: {error}", dir.display())))?;
        let now = clock.now();
        let path = dir.join(log_file_name(&now));
        let file = open_append(&path)
            .map_err(|error| LogError::Unavailable(format!("The log file {} could not be opened: {error}", path.display())))?;
        Ok(Logger { dir, clock, path, date: now.local_date(), file: Some(file) })
    }

    /// Absolute path of the file currently open: what `log:get-path` returns
    /// and `log:reveal` shows. Changes after a rollover.
    pub fn path(&self) -> PathBuf {
        self.path.clone()
    }

    /// Writes one line stamped with the clock's current moment, rolling over
    /// to the new local day's file first when the local date has changed
    /// since the open file was opened. Returns the `log:entry` payload for
    /// the caller to emit. A failed write is swallowed (logging never fails
    /// the operation being logged); the entry is still returned.
    pub fn log(&mut self, level: LogLevel, message: &str) -> LogEntry {
        let now = self.clock.now();
        let today = now.local_date();
        if today != self.date {
            self.file = None;
            self.path = self.dir.join(log_file_name(&now));
            self.date = today;
        }
        if self.file.is_none() {
            self.file = open_append(&self.path).ok();
        }
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(format_log_line(&now, level, message).as_bytes());
        }
        LogEntry { level, message: message.to_string(), ts: now.epoch_ms }
    }

    /// `log:clear`: truncates the open file to zero bytes and keeps
    /// appending to it.
    pub fn clear(&mut self) -> Result<(), LogError> {
        // The append handle may lack the write access truncation needs on
        // Windows, so truncate through a fresh handle and reopen for append.
        self.file = None;
        let truncated = OpenOptions::new().create(true).write(true).truncate(true).open(&self.path);
        if let Err(error) = truncated {
            self.file = open_append(&self.path).ok();
            return Err(LogError::Io(format!("The log file {} could not be cleared: {error}", self.path.display())));
        }
        drop(truncated);
        let reopened = open_append(&self.path)
            .map_err(|error| LogError::Io(format!("The log file {} could not be reopened: {error}", self.path.display())))?;
        self.file = Some(reopened);
        Ok(())
    }
}
