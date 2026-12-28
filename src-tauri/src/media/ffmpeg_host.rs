//! Where an ffmpeg command runs: on the NAS over SSH exec, or as a process on
//! this PC. The trim, rotate and crop routines drive either through
//! [`FfmpegHost`], so they are the same code for both and testable with a
//! scripted fake.

use std::future::Future;
use std::ops::ControlFlow;
use std::time::Duration;

use crate::desktop::logger::LogLevel;
use crate::remote::shell_quote::sh_quote;
use crate::remote::{ExecOutput, RemoteSession, SessionError, SessionErrorKind};

use super::ffmpeg::{parse_progress_seconds, shell_from_args};

/// How long a cleanup `rm` may take.
const REMOVE_TIMEOUT: Duration = Duration::from_secs(60);

/// Logs a line (`log(level, message)` in the JS routines).
pub type LogFn<'a> = &'a (dyn Fn(LogLevel, &str) + Send + Sync);

/// Receives the seconds of media an ffmpeg run has processed so far, as its
/// progress lines report them. Returning `Break` cancels the run.
pub type ProgressSink<'a> = &'a mut (dyn FnMut(f64) -> ControlFlow<()> + Send);

/// How long a server-side edit may run before it is given up on (10 min).
pub const SERVER_EDIT_TIMEOUT: Duration = Duration::from_secs(600);

/// What a finished ffmpeg run left behind. `stderr` is everything ffmpeg
/// printed to its diagnostic output (a server host carries it merged with
/// stdout; ffmpeg prints nothing meaningful to stdout when writing a file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegRun {
    pub code: i32,
    pub stderr: String,
}

/// Why a run produced no [`FfmpegRun`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerError {
    /// The progress sink asked to stop; the process was killed (or the channel
    /// closed) before this returned.
    Canceled,
    /// It could not run at all or was cut off: no such binary, the SSH
    /// channel dropped, the timeout elapsed. Carries the message.
    Failed(String),
}

impl std::fmt::Display for RunnerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunnerError::Canceled => formatter.write_str("Canceled"),
            RunnerError::Failed(message) => formatter.write_str(message),
        }
    }
}

/// A machine that can run ffmpeg and delete a file on itself.
pub trait FfmpegHost: Send + Sync {
    /// Runs ffmpeg with `args` (no leading `ffmpeg`). Calls `on_progress`
    /// with the seconds processed whenever a progress line arrives
    /// ([`super::ffmpeg::parse_progress_seconds`]); a `Break` kills the run
    /// and returns [`RunnerError::Canceled`]. A non-zero exit is an `Ok` with
    /// its code.
    fn run(
        &self,
        args: &[String],
        on_progress: ProgressSink<'_>,
    ) -> impl Future<Output = Result<FfmpegRun, RunnerError>> + Send;

    /// Deletes a file on the host, quietly: a missing file or a failure is not
    /// an error.
    fn remove_file(&self, path: &str) -> impl Future<Output = ()> + Send;
}

/// Runs a command on the NAS and collects its output, giving up after
/// `timeout` with the error `SSH exec timed out after <ms>ms: <command>`
/// (kind `Other`). A non-zero exit is an `Ok` (`execWithTimeout`).
pub async fn exec_with_timeout<S: RemoteSession>(
    session: &S,
    command: &str,
    timeout: Duration,
) -> Result<ExecOutput, SessionError> {
    match tokio::time::timeout(timeout, session.exec(command)).await {
        Ok(result) => result,
        Err(_) => Err(timed_out(command, timeout)),
    }
}

fn timed_out(command: &str, timeout: Duration) -> SessionError {
    SessionError::new(
        SessionErrorKind::Other,
        format!("SSH exec timed out after {}ms: {command}", timeout.as_millis()),
    )
}

/// Reads ffmpeg's progress out of its output as it arrives. ffmpeg ends each
/// progress line with `\r`, and a chunk can cut a line anywhere, so only
/// complete lines are read for their time.
#[derive(Default)]
pub struct ProgressReader {
    unread: Vec<u8>,
}

impl ProgressReader {
    /// Feeds the next chunk; every complete progress line in it is reported.
    /// `Break` as soon as the sink asks to stop.
    pub fn feed(&mut self, chunk: &[u8], on_progress: ProgressSink<'_>) -> ControlFlow<()> {
        self.unread.extend_from_slice(chunk);
        let Some(last_break) = self.unread.iter().rposition(|byte| *byte == b'\r' || *byte == b'\n') else {
            return ControlFlow::Continue(());
        };
        let complete: Vec<u8> = self.unread.drain(..=last_break).collect();
        for line in String::from_utf8_lossy(&complete).split(['\r', '\n']) {
            if let Some(seconds) = parse_progress_seconds(line) {
                if on_progress(seconds).is_break() {
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    }
}

/// ffmpeg on the NAS, over the browse pool's SSH session.
///
/// `run` executes [`super::ffmpeg::shell_from_args`] of the arguments with `
/// 2>&1` appended, through `exec_streamed`, so the progress lines (which
/// ffmpeg writes to stderr) arrive as the command runs; the collected output
/// is the run's `stderr`. A `Break` from the sink closes the channel
/// ([`RunnerError::Canceled`]); running past [`SERVER_EDIT_TIMEOUT`] fails
/// with the `exec_with_timeout` message; an argument ffmpeg's shell line cannot
/// carry (a control character) fails without running anything. `remove_file`
/// runs `rm -f -- '<path>'`.
pub struct ServerHost<'a, S: RemoteSession> {
    pub session: &'a S,
    pub timeout: Duration,
}

impl<'a, S: RemoteSession> ServerHost<'a, S> {
    pub fn new(session: &'a S) -> ServerHost<'a, S> {
        ServerHost { session, timeout: SERVER_EDIT_TIMEOUT }
    }
}

impl<S: RemoteSession> FfmpegHost for ServerHost<'_, S> {
    async fn run(&self, args: &[String], on_progress: ProgressSink<'_>) -> Result<FfmpegRun, RunnerError> {
        let command = format!("{} 2>&1", shell_from_args(args).map_err(|error| RunnerError::Failed(error.to_string()))?);
        let mut collected: Vec<u8> = Vec::new();
        let mut reader = ProgressReader::default();
        let mut canceled = false;
        let mut on_chunk = |chunk: &[u8]| {
            collected.extend_from_slice(chunk);
            let flow = reader.feed(chunk, on_progress);
            canceled = flow.is_break();
            flow
        };
        let outcome = tokio::time::timeout(self.timeout, self.session.exec_streamed(&command, &mut on_chunk)).await;
        match outcome {
            Err(_) => Err(RunnerError::Failed(timed_out(&command, self.timeout).message)),
            Ok(_) if canceled => Err(RunnerError::Canceled),
            Ok(Err(error)) => Err(RunnerError::Failed(error.message)),
            Ok(Ok(code)) => Ok(FfmpegRun { code, stderr: String::from_utf8_lossy(&collected).into_owned() }),
        }
    }

    async fn remove_file(&self, path: &str) {
        let Ok(quoted) = sh_quote(path) else { return };
        let _ = exec_with_timeout(self.session, &format!("rm -f -- {quoted}"), REMOVE_TIMEOUT).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reports(chunks: &[&str]) -> Vec<f64> {
        let mut reader = ProgressReader::default();
        let mut seen = Vec::new();
        for chunk in chunks {
            let _ = reader.feed(chunk.as_bytes(), &mut |seconds| {
                seen.push(seconds);
                ControlFlow::Continue(())
            });
        }
        seen
    }

    #[test]
    fn a_progress_line_cut_across_chunks_is_read_once_it_is_complete() {
        let seen = reports(&["frame=1 time=00:00:01", ".50 bitrate=1\rframe=2 time=00:00:03.00 bitrate=1\r"]);
        assert_eq!(seen, [1.5, 3.0]);
    }

    #[test]
    fn a_line_still_open_is_not_reported() {
        assert!(reports(&["frame=1 time=00:00:01.50 bitrate=1"]).is_empty());
    }

    #[test]
    fn a_break_from_the_sink_stops_the_reader() {
        let mut reader = ProgressReader::default();
        let flow = reader.feed(b"time=00:00:01.00 x\r", &mut |_| ControlFlow::Break(()));
        assert!(flow.is_break());
    }
}
