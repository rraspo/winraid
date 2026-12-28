//! The size scanner: lists one folder level over SFTP, then sizes each
//! subfolder over SSH exec, streaming results as they resolve. Ports
//! `_scanSizeLevel` and the `remote:size-scan`, `remote:size-scan-subtree`
//! and `remote:size-cancel` handlers of `electron/main.js`.
//!
//! One level (`scan` on the connection's root, `scan_subtree` on a drilled
//! folder):
//!
//! 1. The folder is read with `read_dir`; [`super::tools::children_from_listing`]
//!    turns it into children. A read that fails fails the level with
//!    [`scan_error_message`].
//! 2. If the scan was cancelled meanwhile, nothing is emitted and the level
//!    ends.
//! 3. One `size:level` event carries every child as
//!    [`super::tools::level_entry`] (files sized, folders pending at 0 KB,
//!    mount points flagged) under `parentPath`, then one `size:progress`
//!    `{ path: <folder>, count: <children> }` (full scans only).
//! 4. Every directory child that is not a mount point is sized through the
//!    connection's limiter (at most `SIZE_SLOTS` size commands at once on
//!    the connection, shared by every scan and drill on it; one limiter per
//!    connection id). Each result is emitted as soon as it resolves as a
//!    `size:level` event holding that one entry, followed (full scans only) by
//!    `size:progress { path: <that folder>, count: <children> }`. The
//!    provider's `touch` is called before each sizing.
//! 5. A cancelled scan stops starting commands and emits nothing more.
//!
//! Sizing one folder (`_sizeOne`):
//!
//! - The tool is the connection's detected tool (probe run once per
//!   connection id and remembered; a failed probe means `du`), adjusted by
//!   [`super::tools::tool_for_path`] against the mount table read once per
//!   scan (`cat /proc/mounts`; a failed read means no mounts).
//! - The command is [`super::tools::size_command`] run with `exec_timeout`.
//! - Output that does not parse with a fast tool, or a fast tool that exits
//!   non-zero, is retried with `du`.
//! - `du` output that does not parse, a non-zero exit with nothing parseable,
//!   a refused or unavailable exec channel, a lost channel, a timeout and a
//!   path that cannot be quoted all FAIL the folder: it is emitted with
//!   [`super::tools::failed_entry`] and a warning is logged naming the path
//!   and the reason (`[size-scan] size failed: <path> - <reason>`). Never a
//!   silent `0 B`.
//! - A non-zero `du` exit that still printed a parseable size (permission
//!   denied somewhere below) reports that size, and logs a warning naming the
//!   path and du's message.
//!
//! Scan lifecycle (full scan):
//!
//! - Starting a scan for a connection supersedes the one in flight: the old
//!   one is marked cancelled, emits nothing more (no `size:done`), and when it
//!   finishes it must NOT unregister the newer scan.
//! - `size:done { totalFolders: <children of the root>, elapsedMs }` ends a
//!   scan that completed and is still the current one.
//! - While a full scan runs, a heartbeat every `heartbeat_interval` touches
//!   the provider and emits `size:progress` with the last path and count, so
//!   the renderer's no-progress watchdog sees "still working". Nothing is
//!   emitted after the scan returns.
//! - A failure (no session, unreadable root) emits `size:error
//!   { connectionId, error }` and returns the same message.
//! - `scan_subtree` never emits progress, done or error events and is not
//!   stopped by `cancel`; it only emits `size:level`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::{json, Value};
use tokio::sync::OnceCell;

use crate::config::validate_remote_path;
use crate::desktop::logger::LogLevel;
use crate::remote::downloads::SessionProvider;
use crate::remote::limiter::{ChannelLimiters, SIZE_SLOTS};
use crate::remote::{ExecOutput, RemoteSession};
use crate::watcher::service::LogFn;

use super::tools::{
    children_from_listing, failed_entry, level_entry, parse_mounts, parse_probe, parse_size_kb,
    pick_size_tool, probe_command, size_command, sized_entry, tool_for_path, Child, LevelEntry, LevelStatus, SizeTool,
    MOUNTS_COMMAND,
};

const CONNECTION_UNAVAILABLE: &str = "Connection unavailable";

/// One event pushed to the renderer.
#[derive(Debug, Clone, PartialEq)]
pub enum SizeEvent {
    /// `size:level`: `{ connectionId, parentPath, entries }`.
    Level { connection_id: String, parent_path: String, entries: Vec<LevelEntry> },
    /// `size:progress`: `{ connectionId, path, count, elapsedMs }`.
    Progress { connection_id: String, path: String, count: usize, elapsed_ms: u64 },
    /// `size:done`: `{ connectionId, totalFolders, elapsedMs }`.
    Done { connection_id: String, total_folders: usize, elapsed_ms: u64 },
    /// `size:error`: `{ connectionId, error }`.
    Error { connection_id: String, error: String },
}

impl SizeEvent {
    /// The push channel: `size:level`, `size:progress`, `size:done` or
    /// `size:error`.
    pub fn channel(&self) -> &'static str {
        match self {
            SizeEvent::Level { .. } => "size:level",
            SizeEvent::Progress { .. } => "size:progress",
            SizeEvent::Done { .. } => "size:done",
            SizeEvent::Error { .. } => "size:error",
        }
    }

    /// The payload exactly as the renderer receives it: camelCase keys, the
    /// entries as [`LevelEntry`] serialises them.
    pub fn payload(&self) -> Value {
        match self {
            SizeEvent::Level { connection_id, parent_path, entries } => {
                json!({ "connectionId": connection_id, "parentPath": parent_path, "entries": entries })
            }
            SizeEvent::Progress { connection_id, path, count, elapsed_ms } => {
                json!({ "connectionId": connection_id, "path": path, "count": count, "elapsedMs": elapsed_ms })
            }
            SizeEvent::Done { connection_id, total_folders, elapsed_ms } => {
                json!({ "connectionId": connection_id, "totalFolders": total_folders, "elapsedMs": elapsed_ms })
            }
            SizeEvent::Error { connection_id, error } => json!({ "connectionId": connection_id, "error": error }),
        }
    }
}

/// Receives every event the scanner emits.
pub type SizeSink = Arc<dyn Fn(SizeEvent) + Send + Sync>;

/// Timings, shortened by tests.
#[derive(Debug, Clone, Copy)]
pub struct ScanOptions {
    /// Longest a size command may run (300 s in production).
    pub exec_timeout: Duration,
    /// Longest the tool probe and the mount-table read may run (15 s).
    pub probe_timeout: Duration,
    /// How often a running full scan emits its liveness `size:progress`
    /// (10 s).
    pub heartbeat_interval: Duration,
}

impl Default for ScanOptions {
    fn default() -> ScanOptions {
        ScanOptions {
            exec_timeout: Duration::from_secs(300),
            probe_timeout: Duration::from_secs(15),
            heartbeat_interval: Duration::from_secs(10),
        }
    }
}

/// A scan or drill that did not run to the end; displays the message the
/// renderer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError(pub String);

impl std::fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ScanError {}

/// How a scan or drill ended: `Ok` when it ran to the end or was cancelled.
pub type ScanOutcome = Result<(), ScanError>;

/// The handler result: `{ ok: true }`, or `{ ok: false, error }`.
pub fn outcome_payload(outcome: &ScanOutcome) -> Value {
    match outcome {
        Ok(()) => json!({ "ok": true }),
        Err(error) => json!({ "ok": false, "error": error.0 }),
    }
}

/// The message for a folder that could not be read: names the folder and the
/// reason, `Could not read /mnt/data: Permission denied`.
pub fn scan_error_message(path: &str, reason: &str) -> String {
    format!("Could not read {path}: {reason}")
}

/// The folder a full scan starts from: the connection's configured remote
/// path with trailing slashes removed, `/` for a missing, empty or all-slash
/// path.
pub fn scan_root(remote_path: Option<&str>) -> String {
    let trimmed = remote_path.unwrap_or_default().trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// A validated scan request (the handlers' argument checks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanArgs {
    pub connection_id: String,
    /// The folder to drill into; `None` for a full scan.
    pub sub_root: Option<String>,
}

/// Validates the positional arguments of `remote:size-scan` (`[connectionId]`)
/// and `remote:size-scan-subtree` (`[connectionId, subRoot]`, with
/// `with_sub_root`). Refusals are the messages the handlers return:
/// `Invalid connectionId` (not a non-blank string), `Invalid subRoot` (not a
/// non-blank string), `Invalid remote path` (fails
/// [`crate::config::validate_remote_path`]). A sub root is returned with
/// trailing slashes removed (`/` stays `/`).
pub fn parse_scan_args(args: &[Value], with_sub_root: bool) -> Result<ScanArgs, String> {
    let is_non_blank = |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|text| !text.trim().is_empty());
    if !is_non_blank(args.first()) {
        return Err("Invalid connectionId".to_string());
    }
    let connection_id = args[0].as_str().unwrap_or_default().to_string();
    if !with_sub_root {
        return Ok(ScanArgs { connection_id, sub_root: None });
    }
    if !is_non_blank(args.get(1)) {
        return Err("Invalid subRoot".to_string());
    }
    if !validate_remote_path(&args[1]) {
        return Err("Invalid remote path".to_string());
    }
    Ok(ScanArgs { connection_id, sub_root: Some(scan_root(args[1].as_str())) })
}

/// Scans and drills, one instance for the app.
pub struct SizeScanner<P: SessionProvider> {
    provider: Arc<P>,
    sink: SizeSink,
    log: LogFn,
    options: ScanOptions,
    /// The sizing tool detected per connection id, probed once.
    tools: Mutex<HashMap<String, Arc<OnceCell<SizeTool>>>>,
    /// One limiter per connection, shared by every scan and drill on it.
    limiters: ChannelLimiters,
    /// The current full scan per connection id.
    scans: Mutex<HashMap<String, Arc<ScanState>>>,
}

/// One full scan's cancel flag.
#[derive(Default)]
struct ScanState {
    cancelled: AtomicBool,
}

impl ScanState {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Reports one level's progress: the folder just listed or sized and the
/// number of children of the level.
type ProgressFn<'a> = &'a (dyn Fn(&str, usize) + Send + Sync);

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// One line of what a command printed, for a log or a failure reason.
fn describe_output(output: &ExecOutput) -> String {
    let text = if output.stderr.trim().is_empty() { output.stdout.trim() } else { output.stderr.trim() };
    match text.lines().next() {
        Some(line) => line.trim().to_string(),
        None if output.code != 0 => format!("exit code {}", output.code),
        None => "no output".to_string(),
    }
}

impl<P: SessionProvider> SizeScanner<P> {
    pub fn new(provider: Arc<P>, sink: SizeSink, log: LogFn) -> SizeScanner<P> {
        SizeScanner::with_options(provider, sink, log, ScanOptions::default())
    }

    pub fn with_options(provider: Arc<P>, sink: SizeSink, log: LogFn, options: ScanOptions) -> SizeScanner<P> {
        SizeScanner {
            provider,
            sink,
            log,
            options,
            tools: Mutex::new(HashMap::new()),
            limiters: ChannelLimiters::new(SIZE_SLOTS),
            scans: Mutex::new(HashMap::new()),
        }
    }

    fn emit(&self, event: SizeEvent) {
        (self.sink)(event);
    }

    /// Makes a new scan the connection's current one, cancelling the one it
    /// supersedes.
    fn register(&self, connection_id: &str) -> Arc<ScanState> {
        let state = Arc::new(ScanState::default());
        if let Some(superseded) = locked(&self.scans).insert(connection_id.to_string(), state.clone()) {
            superseded.cancelled.store(true, Ordering::SeqCst);
        }
        state
    }

    /// Removes the scan from the registry unless a newer one replaced it.
    fn unregister(&self, connection_id: &str, state: &Arc<ScanState>) {
        let mut scans = locked(&self.scans);
        if scans.get(connection_id).is_some_and(|current| Arc::ptr_eq(current, state)) {
            scans.remove(connection_id);
        }
    }

    /// The sizing tool of the connection, probed on the first use only. A
    /// probe that fails or times out means `du`, and is not retried.
    async fn detect_tool<S: RemoteSession>(&self, connection_id: &str, session: &S) -> SizeTool {
        let cell = locked(&self.tools).entry(connection_id.to_string()).or_default().clone();
        *cell
            .get_or_init(|| async {
                let probe = tokio::time::timeout(self.options.probe_timeout, session.exec(&probe_command())).await;
                match probe {
                    Ok(Ok(output)) if output.code == 0 => pick_size_tool(&parse_probe(&output.stdout)),
                    _ => SizeTool::Du,
                }
            })
            .await
    }

    /// The remote's mount table; empty when it cannot be read.
    async fn read_mounts<S: RemoteSession>(&self, session: &S) -> Vec<String> {
        match tokio::time::timeout(self.options.probe_timeout, session.exec(MOUNTS_COMMAND)).await {
            Ok(Ok(output)) if output.code == 0 => parse_mounts(&output.stdout),
            _ => Vec::new(),
        }
    }

    fn warn(&self, message: &str) {
        (self.log)(LogLevel::Warn, message);
    }

    /// Runs one sizing command; the error is the reason it did not run to an
    /// exit.
    async fn run_size_command<S: RemoteSession>(&self, session: &S, tool: SizeTool, path: &str) -> Result<ExecOutput, String> {
        let command = size_command(tool, path).map_err(|error| error.to_string())?;
        match tokio::time::timeout(self.options.exec_timeout, session.exec(&command)).await {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(error)) => Err(error.message),
            Err(_) => Err(format!("timed out after {:?}", self.options.exec_timeout)),
        }
    }

    /// A `du` result: its size when it printed one (warning when it also
    /// exited non-zero, as it does for an unreadable subfolder), else the
    /// reason there is none.
    fn settle_du(&self, path: &str, output: &ExecOutput) -> Result<u64, String> {
        let Some(size_kb) = parse_size_kb(SizeTool::Du, &output.stdout) else { return Err(describe_output(output)) };
        if output.code != 0 {
            self.warn(&format!("[size-scan] size incomplete: {path} - {}", describe_output(output)));
        }
        Ok(size_kb)
    }

    async fn measure<S: RemoteSession>(&self, session: &S, tool: SizeTool, path: &str) -> Result<u64, String> {
        let output = self.run_size_command(session, tool, path).await?;
        if tool == SizeTool::Du {
            return self.settle_du(path, &output);
        }
        // A fast tool only speeds things up: any doubt about its answer is
        // settled by du.
        match parse_size_kb(tool, &output.stdout) {
            Some(size_kb) if output.code == 0 => Ok(size_kb),
            _ => {
                let fallback = self.run_size_command(session, SizeTool::Du, path).await?;
                self.settle_du(path, &fallback)
            }
        }
    }

    /// The recursive size of one folder in kilobytes, `None` (logged with the
    /// path and the reason) when it could not be sized.
    async fn size_one<S: RemoteSession>(&self, session: &S, tool: SizeTool, path: &str) -> Option<u64> {
        match self.measure(session, tool, path).await {
            Ok(size_kb) => Some(size_kb),
            Err(reason) => {
                self.warn(&format!("[size-scan] size failed: {path} - {reason}"));
                None
            }
        }
    }

    /// One level: list `dir_path`, announce it, then size each subfolder
    /// through the connection's limiter, announcing each as it resolves.
    /// Returns the number of children. `scan` is the full scan whose
    /// cancellation stops the level (`None` for a drill).
    #[allow(clippy::too_many_arguments)]
    async fn scan_level<S: RemoteSession>(
        &self,
        connection_id: &str,
        session: &S,
        dir_path: &str,
        tool: SizeTool,
        mounts: &[String],
        scan: Option<&ScanState>,
        on_progress: Option<ProgressFn<'_>>,
    ) -> Result<usize, ScanError> {
        let is_cancelled = || scan.is_some_and(ScanState::is_cancelled);
        let items = session
            .read_dir(dir_path)
            .await
            .map_err(|error| ScanError(scan_error_message(dir_path, &error.message)))?;
        let children = children_from_listing(dir_path, &items);
        if is_cancelled() {
            return Ok(0);
        }
        let count = children.len();
        let entries: Vec<LevelEntry> = children.iter().map(|child| level_entry(child, mounts)).collect();
        let to_size: Vec<&Child> = children
            .iter()
            .zip(&entries)
            .filter(|(child, entry)| child.is_dir && entry.status != Some(LevelStatus::Mount))
            .map(|(child, _)| child)
            .collect();
        self.emit(SizeEvent::Level { connection_id: connection_id.to_string(), parent_path: dir_path.to_string(), entries });
        if let Some(report) = on_progress {
            report(dir_path, count);
        }

        let limiter = self.limiters.for_connection(connection_id);
        join_all(to_size.into_iter().map(|child| {
            limiter.run(async {
                if is_cancelled() {
                    return;
                }
                self.provider.touch(connection_id);
                let size_tool = tool_for_path(tool, &child.path, mounts);
                let size_kb = self.size_one(session, size_tool, &child.path).await;
                if is_cancelled() {
                    return;
                }
                let entry = match size_kb {
                    Some(size_kb) => sized_entry(child, size_kb),
                    None => failed_entry(child),
                };
                self.emit(SizeEvent::Level {
                    connection_id: connection_id.to_string(),
                    parent_path: dir_path.to_string(),
                    entries: vec![entry],
                });
                if let Some(report) = on_progress {
                    report(&child.path, count);
                }
            })
        }))
        .await;
        Ok(count)
    }

    async fn scan_connection(&self, connection_id: &str, root_path: &str, state: &ScanState) -> Result<(), ScanError> {
        let started = Instant::now();
        let session = self.provider.session(connection_id).await.ok_or_else(|| ScanError(CONNECTION_UNAVAILABLE.to_string()))?;
        self.provider.touch(connection_id);
        let tool = self.detect_tool(connection_id, &*session).await;
        let mounts = self.read_mounts(&*session).await;

        let last_reported = Mutex::new((root_path.to_string(), 0usize));
        let report = |path: &str, count: usize| {
            *locked(&last_reported) = (path.to_string(), count);
            self.emit(SizeEvent::Progress {
                connection_id: connection_id.to_string(),
                path: path.to_string(),
                count,
                elapsed_ms: elapsed_ms(started),
            });
        };
        // Liveness for the renderer's no-progress watchdog: "still working"
        // rather than "a level completed".
        let heartbeat = async {
            let interval = self.options.heartbeat_interval;
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            loop {
                ticker.tick().await;
                self.provider.touch(connection_id);
                if !state.is_cancelled() {
                    let (path, count) = locked(&last_reported).clone();
                    self.emit(SizeEvent::Progress {
                        connection_id: connection_id.to_string(),
                        path,
                        count,
                        elapsed_ms: elapsed_ms(started),
                    });
                }
            }
        };
        let level = self.scan_level(connection_id, &*session, root_path, tool, &mounts, Some(state), Some(&report));
        let total_folders = tokio::select! {
            biased;
            level = level => level?,
            () = heartbeat => unreachable!("the heartbeat never ends"),
        };
        if !state.is_cancelled() {
            self.emit(SizeEvent::Done {
                connection_id: connection_id.to_string(),
                total_folders,
                elapsed_ms: elapsed_ms(started),
            });
        }
        Ok(())
    }

    /// A full scan of `root_path` on the connection (`remote:size-scan`):
    /// the level, its folders sized, `size:done`. A provider with no session
    /// fails with `Connection unavailable`, and that failure is also emitted
    /// as `size:error` so the renderer shows it instead of waiting for its
    /// watchdog. Returns `Ok` for a completed or cancelled scan.
    pub async fn scan(&self, connection_id: &str, root_path: &str) -> ScanOutcome {
        let state = self.register(connection_id);
        let root = scan_root(Some(root_path));
        let outcome = self.scan_connection(connection_id, &root, &state).await;
        self.unregister(connection_id, &state);
        if let Err(error) = &outcome {
            self.emit(SizeEvent::Error { connection_id: connection_id.to_string(), error: error.0.clone() });
            (self.log)(LogLevel::Error, &format!("Size scan failed [{connection_id}]: {}", error.0));
        }
        outcome
    }

    /// An on-demand drill into `sub_root` (`remote:size-scan-subtree`): one
    /// level, `size:level` events only. A provider with no session fails with
    /// `Connection unavailable`.
    pub async fn scan_subtree(&self, connection_id: &str, sub_root: &str) -> ScanOutcome {
        let outcome = self.drill(connection_id, &scan_root(Some(sub_root))).await;
        if let Err(error) = &outcome {
            (self.log)(LogLevel::Error, &format!("[size-scan-subtree] failed: {}", error.0));
        }
        outcome
    }

    async fn drill(&self, connection_id: &str, sub_root: &str) -> ScanOutcome {
        let session = self.provider.session(connection_id).await.ok_or_else(|| ScanError(CONNECTION_UNAVAILABLE.to_string()))?;
        self.provider.touch(connection_id);
        let tool = self.detect_tool(connection_id, &*session).await;
        let mounts = self.read_mounts(&*session).await;
        // The pooled session closes after a quiet spell, which a long drill
        // would otherwise reach.
        let keep_alive = async {
            let interval = self.options.heartbeat_interval;
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            loop {
                ticker.tick().await;
                self.provider.touch(connection_id);
            }
        };
        let level = self.scan_level(connection_id, &*session, sub_root, tool, &mounts, None, None);
        tokio::select! {
            biased;
            level = level => level.map(|_| ()),
            () = keep_alive => unreachable!("the keep-alive never ends"),
        }
    }

    /// Stops the connection's full scan at its next checkpoint
    /// (`remote:size-cancel`). Whatever scan is current at that moment is the
    /// one cancelled, also after an earlier superseded scan has finished. A
    /// connection with no scan is a no-op.
    pub fn cancel(&self, connection_id: &str) {
        if let Some(state) = locked(&self.scans).get(connection_id) {
            state.cancelled.store(true, Ordering::SeqCst);
        }
    }

    /// True while a full scan is registered for the connection.
    pub fn is_scanning(&self, connection_id: &str) -> bool {
        locked(&self.scans).contains_key(connection_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(code: i32, stdout: &str, stderr: &str) -> ExecOutput {
        ExecOutput { code, stdout: stdout.to_string(), stderr: stderr.to_string() }
    }

    #[test]
    fn the_reason_is_the_first_line_of_what_the_command_complained_about() {
        let complaint = output(1, "", "du: cannot read directory '/x': Permission denied\ndu: more\n");
        assert_eq!(describe_output(&complaint), "du: cannot read directory '/x': Permission denied");
    }

    #[test]
    fn stdout_stands_in_when_stderr_is_empty() {
        assert_eq!(describe_output(&output(0, "total: lots\n", "")), "total: lots");
    }

    #[test]
    fn a_silent_failure_is_named_by_its_exit_code_and_a_silent_success_by_its_silence() {
        assert_eq!(describe_output(&output(127, "", "  \n")), "exit code 127");
        assert_eq!(describe_output(&output(0, "", "")), "no output");
    }
}
