//! Trim, rotate and crop of a remote video as one job: validate, pick where
//! ffmpeg runs, write to a temporary sibling, move it over the target
//! (`remote:trim-video`, `remote:rotate-video`, `remote:crop-video` and their
//! local fallbacks in `electron/main.js`), now with progress and cancel.

use std::collections::HashMap;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::remote::shell_quote::sh_quote;
use crate::remote::{RemoteSession, SessionError, SessionErrorKind};

use super::crop::{parse_crop_rect, run_crop};
use super::ffmpeg::{
    combine_rotation, parse_duration, parse_rotation, rotate_args, stderr_tail, stream_probe_args,
    supports_display_rotation, CropRect, FfmpegProbe, Rotation,
};
use super::ffmpeg_host::{exec_with_timeout, FfmpegHost, FfmpegRun, LogFn, RunnerError, ServerHost};
use super::trim::{run_trim, EditFailure, TrimJob};

/// What the edit does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EditKind {
    /// Keep `[start, end)` seconds.
    Trim { start: f64, end: f64 },
    /// Add a clockwise rotation of 90, 180 or 270 degrees to the file's own.
    Rotate { degrees: u32 },
    Crop { rect: CropRect },
}

impl EditKind {
    /// `trim`, `rotate` or `crop`: the word in the temporary file's name, the
    /// progress event and the log.
    pub fn name(&self) -> &'static str {
        match self {
            EditKind::Trim { .. } => "trim",
            EditKind::Rotate { .. } => "rotate",
            EditKind::Crop { .. } => "crop",
        }
    }
}

/// A validated edit.
#[derive(Debug, Clone, PartialEq)]
pub struct EditRequest {
    pub path: String,
    pub out_path: String,
    pub kind: EditKind,
}

/// The `opts` of `remote:trim-video`: `{ path, outPath, start, end }`.
/// Checked in this order, each failure the whole reply's `error`: both paths
/// valid remote paths (`Invalid remote path`; `opts` missing or not an object
/// counts as no paths); then `start` and `end` numbers with `start >= 0` and
/// `end > start` (`Invalid trim range`).
pub fn parse_trim_request(opts: &Value) -> Result<EditRequest, String> {
    let (path, out_path) = request_paths(opts)?;
    let seconds = |field: &str| opts.get(field).and_then(Value::as_f64);
    match (seconds("start"), seconds("end")) {
        (Some(start), Some(end)) if start >= 0.0 && end > start => {
            Ok(EditRequest { path, out_path, kind: EditKind::Trim { start, end } })
        }
        _ => Err("Invalid trim range".to_string()),
    }
}

/// Both paths of an edit: valid remote paths with no control character (one
/// would break the shell line the edit runs).
fn request_paths(opts: &Value) -> Result<(String, String), String> {
    let path = |field: &str| {
        opts.get(field)
            .and_then(Value::as_str)
            .filter(|path| crate::remote::is_valid_remote_path(path) && !path.chars().any(char::is_control))
            .map(str::to_string)
    };
    match (path("path"), path("outPath")) {
        (Some(path), Some(out_path)) => Ok((path, out_path)),
        _ => Err("Invalid remote path".to_string()),
    }
}

/// The `opts` of `remote:rotate-video`: `{ path, outPath, degrees }`; paths
/// first, then `degrees` exactly 90, 180 or 270 (`Invalid rotation`; 0 and 45
/// are refused).
pub fn parse_rotate_request(opts: &Value) -> Result<EditRequest, String> {
    let (path, out_path) = request_paths(opts)?;
    match opts.get("degrees").and_then(Value::as_f64) {
        Some(degrees) if degrees == 90.0 || degrees == 180.0 || degrees == 270.0 => {
            Ok(EditRequest { path, out_path, kind: EditKind::Rotate { degrees: degrees as u32 } })
        }
        _ => Err("Invalid rotation".to_string()),
    }
}

/// The `opts` of `remote:crop-video`: `{ path, outPath, rect }`; paths first,
/// then [`super::crop::parse_crop_rect`] (`Invalid crop rectangle`).
pub fn parse_crop_request(opts: &Value) -> Result<EditRequest, String> {
    let (path, out_path) = request_paths(opts)?;
    match opts.get("rect").and_then(parse_crop_rect) {
        Some(rect) => Ok(EditRequest { path, out_path, kind: EditKind::Crop { rect } }),
        None => Err("Invalid crop rectangle".to_string()),
    }
}

/// The temporary file an edit writes before the move:
/// `<dir>/.winraid-<kind>-<now_ms><ext>` beside `out_path`, `dir` being
/// everything before the last `/` (empty when that is the first character, so
/// `/x.mp4` gives `/.winraid-trim-5.mp4`) and `ext` the last `.` of the file
/// name and what follows (empty when there is none or the dot is in a folder
/// name).
pub fn temp_sibling_path(out_path: &str, kind: &str, now_ms: i64) -> String {
    let (dir, name) = match out_path.rfind('/') {
        Some(index) => (&out_path[..index], &out_path[index + 1..]),
        None => ("", out_path),
    };
    format!("{dir}/.winraid-{kind}-{now_ms}{}", extension_of(name))
}

/// The last `.` of a file name and what follows; empty without one.
fn extension_of(name: &str) -> &str {
    name.rfind('.').map_or("", |index| &name[index..])
}

/// Uploads a local file to the NAS (`sftp.fastPut`), creating or truncating
/// the remote file. The browse session has no upload.
pub trait RemoteUpload: Send + Sync {
    fn upload(&self, local: &Path, remote: &str) -> impl Future<Output = Result<(), SessionError>> + Send;
}

/// An ffmpeg on this PC, for when the NAS has none.
pub struct LocalEdit<'a, L: FfmpegHost> {
    pub host: &'a L,
    /// The ffmpeg version, which decides how rotation is written. The pinned
    /// version for a downloaded binary, else what `-version` said.
    pub version: Option<String>,
    /// Where the downloaded source and the local result are staged.
    pub work_dir: &'a Path,
}

/// Everything an edit needs.
pub struct EditEnv<'a, S: RemoteSession, U: RemoteUpload, L: FfmpegHost> {
    pub session: &'a S,
    pub uploader: &'a U,
    /// What `ffmpeg -version` said on the NAS.
    pub server_ffmpeg: FfmpegProbe,
    pub local: Option<LocalEdit<'a, L>>,
    pub now_ms: &'a (dyn Fn() -> i64 + Send + Sync),
    pub log: LogFn<'a>,
}

/// Which stage an edit is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditPhase {
    /// Pulling the source to this PC (local mode only).
    Download,
    /// ffmpeg is running.
    Encode,
    /// Pushing the result back (local mode only).
    Upload,
}

/// A progress report. `fraction` (0 to 1) is only known while encoding and
/// only when ffmpeg's duration is. A `Break` from the sink cancels the edit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditProgress {
    pub phase: EditPhase,
    pub fraction: Option<f64>,
}

/// The outcome of an edit.
#[derive(Debug, Clone, PartialEq)]
pub enum EditReply {
    Done {
        out_path: String,
        /// Trim only: the cut is on the requested frame (not degraded).
        exact: Option<bool>,
        /// The file name and folder of the result, for the activity entry
        /// (`/` when the result sits in the root).
        uploaded_name: String,
        dest_dir: String,
    },
    Failed(String),
    Canceled,
}

impl EditReply {
    /// `{ ok: true, outPath }` plus `exact` for a trim;
    /// `{ ok: false, error }`; `{ ok: false, canceled: true }`.
    pub fn to_json(&self) -> Value {
        match self {
            EditReply::Done { out_path, exact, .. } => {
                let mut reply = json!({ "ok": true, "outPath": out_path });
                if let Some(exact) = exact {
                    reply["exact"] = Value::Bool(*exact);
                }
                reply
            }
            EditReply::Failed(error) => json!({ "ok": false, "error": error }),
            EditReply::Canceled => json!({ "ok": false, "canceled": true }),
        }
    }
}

/// Runs one edit.
///
/// Where it runs: on the NAS when `server_ffmpeg.available` (through
/// [`super::ffmpeg_host::ServerHost`], nothing crosses the network); else on
/// this PC when `local` is set; else `Failed("ffmpeg is not available on the
/// NAS or this PC.")`.
///
/// NAS flow: the edit writes to [`temp_sibling_path`] (`now_ms` read once),
/// then `mv -f -- '<temp>' '<out_path>'` (an exec, 60 s limit) moves it over
/// the target, so the target is never half written. Trim runs
/// [`super::trim::run_trim`], crop [`super::crop::run_crop`], rotate reads the
/// file's rotation with one stream probe, combines it with the requested
/// degrees ([`super::ffmpeg::combine_rotation`]) and runs one
/// [`super::ffmpeg::rotate_args`] (display-matrix or legacy tag by
/// [`super::ffmpeg::supports_display_rotation`] of the NAS version).
///
/// Local flow: the source is downloaded to `work_dir/in-<now_ms><ext>`, the
/// edit runs on this PC into `work_dir/out-<now_ms><ext>` (same routines, the
/// local host), the result is uploaded to the temporary sibling on the NAS
/// and moved with the same `mv -f`. Both local files are removed in every
/// outcome. A local rotate probes the downloaded copy.
///
/// Failure: ffmpeg failing, an upload or download failing or the move failing
/// is `Failed(message)`, the temporary file on the NAS is deleted with `rm -f
/// -- '<temp>'` (after a failed move too, whose message is the move's stderr
/// trimmed, or `Could not finalize <trimmed|rotated|cropped> file` when
/// empty), and the target is untouched.
///
/// Cancel: a `Break` from `on_progress` at any stage (a download chunk, an
/// encode report, an upload) stops the work, deletes the temporary files on
/// both machines and returns `Canceled`. The target is untouched and no
/// ffmpeg run starts after the `Break`.
pub async fn run_edit<S, U, L>(
    env: &EditEnv<'_, S, U, L>,
    request: &EditRequest,
    on_progress: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send),
) -> EditReply
where
    S: RemoteSession,
    U: RemoteUpload,
    L: FfmpegHost,
{
    let now = (env.now_ms)();
    let temp = temp_sibling_path(&request.out_path, request.kind.name(), now);
    let server = ServerHost::new(env.session);

    if env.server_ffmpeg.available {
        let version = env.server_ffmpeg.version.as_deref();
        let edited = edit_with(&server, version, request, &request.path, &temp, env.log, on_progress).await;
        return match edited {
            Ok(exact) => finish(env, request, &temp, exact, &server).await,
            Err(failure) => abandon(&server, &temp, failure).await,
        };
    }
    let Some(local) = &env.local else {
        return EditReply::Failed("ffmpeg is not available on the NAS or this PC.".to_string());
    };

    let local_input = local.work_dir.join(format!("in-{now}{}", extension_of(&request.path)));
    let local_output = local.work_dir.join(format!("out-{now}{}", extension_of(&request.out_path)));
    let reply = edit_locally(env, local, request, &temp, (&local_input, &local_output), &server, on_progress).await;
    let _ = std::fs::remove_file(&local_input);
    let _ = std::fs::remove_file(&local_output);
    reply
}

const MOVE_TIMEOUT: Duration = Duration::from_secs(60);

/// The edit itself on one host: the NAS's ffmpeg or this PC's. Returns whether
/// a trim landed exactly on the requested frame (`None` for the other edits).
async fn edit_with<H: FfmpegHost>(
    host: &H,
    version: Option<&str>,
    request: &EditRequest,
    input: &str,
    output: &str,
    log: LogFn<'_>,
    on_progress: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send),
) -> Result<Option<bool>, EditFailure> {
    let mut encode_fraction = |fraction: f64| on_progress(EditProgress { phase: EditPhase::Encode, fraction: Some(fraction) });
    match request.kind {
        EditKind::Trim { start, end } => {
            let job = TrimJob { input, output, start, end };
            run_trim(host, job, log, &mut encode_fraction).await.map(|outcome| Some(!outcome.degraded))
        }
        EditKind::Crop { rect } => run_crop(host, input, output, rect, log, &mut encode_fraction).await.map(|()| None),
        EditKind::Rotate { degrees } => {
            rotate(host, version, degrees, input, output, &mut encode_fraction).await.map(|()| None)
        }
    }
}

/// Adds `degrees` to the rotation the file has and rewrites it losslessly.
async fn rotate<H: FfmpegHost>(
    host: &H,
    version: Option<&str>,
    degrees: u32,
    input: &str,
    output: &str,
    on_fraction: &mut (dyn FnMut(f64) -> ControlFlow<()> + Send),
) -> Result<(), EditFailure> {
    let probe = match host.run(&stream_probe_args(input), &mut |_| ControlFlow::Continue(())).await {
        Ok(probe) => probe,
        Err(RunnerError::Canceled) => return Err(EditFailure::Canceled),
        Err(RunnerError::Failed(message)) => return Err(EditFailure::Failed(message)),
    };
    let wanted = Rotation {
        degrees: combine_rotation(parse_rotation(&probe.stderr), degrees),
        modern: supports_display_rotation(version),
    };
    let args = rotate_args(input, output, wanted).map_err(EditFailure::Failed)?;
    let duration = parse_duration(&probe.stderr).filter(|seconds| *seconds > 0.0);
    let mut on_seconds = |seconds: f64| match duration {
        Some(total) => on_fraction((seconds / total).clamp(0.0, 1.0)),
        None => ControlFlow::Continue(()),
    };
    match host.run(&args, &mut on_seconds).await {
        Ok(FfmpegRun { code: 0, .. }) => Ok(()),
        Ok(run) => {
            let tail = stderr_tail(&run.stderr);
            Err(EditFailure::Failed(if tail.is_empty() { format!("ffmpeg exited {}", run.code) } else { tail }))
        }
        Err(RunnerError::Canceled) => Err(EditFailure::Canceled),
        Err(RunnerError::Failed(message)) => Err(EditFailure::Failed(message)),
    }
}

/// Moves the finished temporary file over the target, so the target is never
/// half written.
async fn finish<S, U, L>(
    env: &EditEnv<'_, S, U, L>,
    request: &EditRequest,
    temp: &str,
    exact: Option<bool>,
    server: &ServerHost<'_, S>,
) -> EditReply
where
    S: RemoteSession,
    U: RemoteUpload,
    L: FfmpegHost,
{
    match move_into_place(env.session, temp, &request.out_path, request.kind).await {
        Ok(()) => {
            let (dest_dir, uploaded_name) = match request.out_path.rfind('/') {
                Some(0) | None => ("/".to_string(), request.out_path.trim_start_matches('/').to_string()),
                Some(index) => (request.out_path[..index].to_string(), request.out_path[index + 1..].to_string()),
            };
            EditReply::Done { out_path: request.out_path.clone(), exact, uploaded_name, dest_dir }
        }
        Err(message) => {
            server.remove_file(temp).await;
            EditReply::Failed(message)
        }
    }
}

async fn move_into_place<S: RemoteSession>(
    session: &S,
    temp: &str,
    out_path: &str,
    kind: EditKind,
) -> Result<(), String> {
    let quote = |path: &str| sh_quote(path).map_err(|error| error.to_string());
    let command = format!("mv -f -- {} {}", quote(temp)?, quote(out_path)?);
    let unfinished = || {
        let done = match kind {
            EditKind::Trim { .. } => "trimmed",
            EditKind::Rotate { .. } => "rotated",
            EditKind::Crop { .. } => "cropped",
        };
        format!("Could not finalize {done} file")
    };
    match exec_with_timeout(session, &command, MOVE_TIMEOUT).await {
        Ok(output) if output.code == 0 => Ok(()),
        Ok(output) => {
            let message = output.stderr.trim();
            Err(if message.is_empty() { unfinished() } else { message.to_string() })
        }
        Err(error) => Err(error.message),
    }
}

/// The edit stopped: the temporary file goes and the reply says why.
async fn abandon<S: RemoteSession>(server: &ServerHost<'_, S>, temp: &str, failure: EditFailure) -> EditReply {
    server.remove_file(temp).await;
    match failure {
        EditFailure::Failed(message) => EditReply::Failed(message),
        EditFailure::Canceled => EditReply::Canceled,
    }
}

/// Download, edit here, upload, move: the NAS has no ffmpeg.
async fn edit_locally<S, U, L>(
    env: &EditEnv<'_, S, U, L>,
    local: &LocalEdit<'_, L>,
    request: &EditRequest,
    temp: &str,
    (local_input, local_output): (&Path, &Path),
    server: &ServerHost<'_, S>,
    on_progress: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send),
) -> EditReply
where
    S: RemoteSession,
    U: RemoteUpload,
    L: FfmpegHost,
{
    let phase = |phase: EditPhase| EditProgress { phase, fraction: None };

    if on_progress(phase(EditPhase::Download)).is_break() {
        return EditReply::Canceled;
    }
    let mut on_bytes = |_written: u64| on_progress(phase(EditPhase::Download));
    match env.session.download(&request.path, local_input, &mut on_bytes).await {
        Ok(()) => {}
        Err(error) if error.kind == SessionErrorKind::Canceled => return EditReply::Canceled,
        Err(error) => return EditReply::Failed(error.message),
    }

    let input = local_input.to_string_lossy();
    let output = local_output.to_string_lossy();
    let edited = edit_with(local.host, local.version.as_deref(), request, &input, &output, env.log, on_progress).await;
    let exact = match edited {
        Ok(exact) => exact,
        Err(EditFailure::Failed(message)) => return EditReply::Failed(message),
        Err(EditFailure::Canceled) => return EditReply::Canceled,
    };

    if on_progress(phase(EditPhase::Upload)).is_break() {
        return abandon(server, temp, EditFailure::Canceled).await;
    }
    if let Err(error) = env.uploader.upload(local_output, temp).await {
        return abandon(server, temp, EditFailure::Failed(error.message)).await;
    }
    finish(env, request, temp, exact, server).await
}

/// The edits in flight, one per remote file, so a renderer's cancel finds the
/// right one and a second edit of a file being edited is refused.
#[derive(Default)]
pub struct EditRegistry {
    running: Mutex<HashMap<(String, String), Arc<AtomicBool>>>,
}

impl EditRegistry {
    pub fn new() -> EditRegistry {
        EditRegistry::default()
    }

    /// Registers an edit of `path` on the connection and returns its cancel
    /// flag. A file that already has an edit running is refused with `This
    /// file is already being edited`.
    pub fn begin(&self, connection_id: &str, path: &str) -> Result<Arc<AtomicBool>, String> {
        let key = (connection_id.to_string(), path.to_string());
        let mut running = self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if running.contains_key(&key) {
            return Err("This file is already being edited".to_string());
        }
        let flag = Arc::new(AtomicBool::new(false));
        running.insert(key, flag.clone());
        Ok(flag)
    }

    /// Sets the cancel flag of the edit of `path`; false when none is running.
    pub fn cancel(&self, connection_id: &str, path: &str) -> bool {
        let running = self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match running.get(&(connection_id.to_string(), path.to_string())) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Forgets the edit (done, failed or canceled); the file can be edited
    /// again.
    pub fn finish(&self, connection_id: &str, path: &str) {
        let mut running = self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        running.remove(&(connection_id.to_string(), path.to_string()));
    }
}
