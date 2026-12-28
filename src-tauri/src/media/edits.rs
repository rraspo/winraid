//! Trim, rotate and crop of a remote video as one job: validate, pick where
//! ffmpeg runs, write to a temporary sibling, move it over the target
//! (`remote:trim-video`, `remote:rotate-video`, `remote:crop-video` and their
//! local fallbacks in `electron/main.js`), now with progress and cancel.

use std::collections::HashMap;
use std::future::Future;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::remote::{RemoteSession, SessionError};

use super::ffmpeg::{CropRect, FfmpegProbe};
use super::ffmpeg_host::{FfmpegHost, LogFn};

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
pub fn parse_trim_request(_opts: &Value) -> Result<EditRequest, String> {
    todo!("validate a trim request")
}

/// The `opts` of `remote:rotate-video`: `{ path, outPath, degrees }`; paths
/// first, then `degrees` exactly 90, 180 or 270 (`Invalid rotation`; 0 and 45
/// are refused).
pub fn parse_rotate_request(_opts: &Value) -> Result<EditRequest, String> {
    todo!("validate a rotate request")
}

/// The `opts` of `remote:crop-video`: `{ path, outPath, rect }`; paths first,
/// then [`super::crop::parse_crop_rect`] (`Invalid crop rectangle`).
pub fn parse_crop_request(_opts: &Value) -> Result<EditRequest, String> {
    todo!("validate a crop request")
}

/// The temporary file an edit writes before the move:
/// `<dir>/.winraid-<kind>-<now_ms><ext>` beside `out_path`, `dir` being
/// everything before the last `/` (empty when that is the first character, so
/// `/x.mp4` gives `/.winraid-trim-5.mp4`) and `ext` the last `.` of the file
/// name and what follows (empty when there is none or the dot is in a folder
/// name).
pub fn temp_sibling_path(_out_path: &str, _kind: &str, _now_ms: i64) -> String {
    todo!("name the temporary file")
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
        todo!("shape the edit reply")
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
    _env: &EditEnv<'_, S, U, L>,
    _request: &EditRequest,
    _on_progress: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send),
) -> EditReply
where
    S: RemoteSession,
    U: RemoteUpload,
    L: FfmpegHost,
{
    todo!("run the edit")
}

/// The edits in flight, one per remote file, so a renderer's cancel finds the
/// right one and a second edit of a file being edited is refused.
#[derive(Default)]
pub struct EditRegistry {
    #[allow(dead_code)]
    running: Mutex<HashMap<(String, String), Arc<AtomicBool>>>,
}

impl EditRegistry {
    pub fn new() -> EditRegistry {
        EditRegistry::default()
    }

    /// Registers an edit of `path` on the connection and returns its cancel
    /// flag. A file that already has an edit running is refused with `This
    /// file is already being edited`.
    pub fn begin(&self, _connection_id: &str, _path: &str) -> Result<Arc<AtomicBool>, String> {
        todo!("register an edit")
    }

    /// Sets the cancel flag of the edit of `path`; false when none is running.
    pub fn cancel(&self, _connection_id: &str, _path: &str) -> bool {
        todo!("cancel an edit")
    }

    /// Forgets the edit (done, failed or canceled); the file can be edited
    /// again.
    pub fn finish(&self, _connection_id: &str, _path: &str) {
        todo!("unregister an edit")
    }
}
