//! Where an ffmpeg command runs: on the NAS over SSH exec, or as a process on
//! this PC. The trim, rotate and crop routines drive either through
//! [`FfmpegHost`], so they are the same code for both and testable with a
//! scripted fake.

use std::future::Future;
use std::ops::ControlFlow;
use std::time::Duration;

use crate::desktop::logger::LogLevel;
use crate::remote::{ExecOutput, RemoteSession, SessionError};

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
    _session: &S,
    _command: &str,
    _timeout: Duration,
) -> Result<ExecOutput, SessionError> {
    todo!("run a command with a deadline")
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
    async fn run(&self, _args: &[String], _on_progress: ProgressSink<'_>) -> Result<FfmpegRun, RunnerError> {
        todo!("run ffmpeg on the NAS")
    }

    async fn remove_file(&self, _path: &str) {
        todo!("remove a file on the NAS")
    }
}
