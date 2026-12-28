//! The ffmpeg that runs on this PC when the NAS has none: finding it and
//! downloading it (`electron/ffmpeg-local.js`). The binary comes from, in
//! order: a path the user located (saved in config as `trimFfmpegPath`), a
//! copy this app downloaded into `<userData>/ffmpeg/ffmpeg.exe`, or the
//! system `PATH`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::ffmpeg::FfmpegProbe;

/// Where a local ffmpeg was found. Only a downloaded binary is the pinned
/// build, so only its era is known without probing; a located or PATH one can
/// be any vintage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegSource {
    /// `custom` in the IPC payload.
    Custom,
    /// `downloaded`.
    Downloaded,
    /// `path`.
    Path,
}

impl FfmpegSource {
    /// `custom`, `downloaded` or `path`.
    pub fn as_str(&self) -> &'static str {
        match self {
            FfmpegSource::Custom => "custom",
            FfmpegSource::Downloaded => "downloaded",
            FfmpegSource::Path => "path",
        }
    }
}

/// `<data_dir>/ffmpeg/ffmpeg.exe`.
pub fn downloaded_ffmpeg_path(_data_dir: &Path) -> PathBuf {
    todo!("downloaded ffmpeg path")
}

/// A binary to try and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: String,
    pub source: FfmpegSource,
}

/// The candidates in the order they are tried: the custom path (skipped when
/// absent or empty), the downloaded copy, and the bare name `ffmpeg` (resolved
/// through `PATH` when spawned).
pub fn candidates(_data_dir: &Path, _custom_path: Option<&str>) -> Vec<Candidate> {
    todo!("list the ffmpeg candidates")
}

/// Runs `<path> -version` and reads the answer. `available: false` when the
/// process cannot start, exits non-zero, or does not say `ffmpeg version`.
pub trait BinaryProbe: Send + Sync {
    fn probe(&self, path: &str) -> impl Future<Output = FfmpegProbe> + Send;
}

/// A working local ffmpeg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFfmpeg {
    pub path: String,
    pub source: FfmpegSource,
    pub version: Option<String>,
}

/// The first candidate that probes as available. The downloaded copy is only
/// probed when `exists` says the file is there; the custom and PATH
/// candidates are probed unconditionally (a missing custom file simply fails
/// its probe). `None` when none works.
pub async fn find_local_ffmpeg<P: BinaryProbe>(
    _data_dir: &Path,
    _custom_path: Option<&str>,
    _probe: &P,
    _exists: &(dyn Fn(&Path) -> bool + Send + Sync),
) -> Option<LocalFfmpeg> {
    todo!("find the local ffmpeg")
}

/// Fetches one URL into a file. Reports the fraction received (0 to 1, only
/// when the server states a length) and stops when `cancel` is set.
pub trait Downloader: Send + Sync {
    fn fetch(
        &self,
        url: &str,
        destination: &Path,
        on_progress: &mut (dyn FnMut(f64) + Send),
        cancel: &AtomicBool,
    ) -> impl Future<Output = Result<(), FetchError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// `cancel` was set; the partial file may be left behind.
    Canceled,
    /// A non-200 answer: the message is `Download failed (HTTP <status>)`.
    Failed(String),
}

/// Unpacks a zip. The archive nests `<build name>/bin/ffmpeg.exe`; the
/// extractor only unpacks into `destination`, it does not look for the file.
pub trait Extractor: Send + Sync {
    fn extract(&self, archive: &Path, destination: &Path) -> impl Future<Output = Result<(), String>> + Send;
}

/// The result of [`download_ffmpeg`], serialised as the renderer expects:
/// `{ ok: true, path, version, source }` (`source` is the URL that served
/// it), `{ ok: false, canceled: true }` or `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Done { path: PathBuf, version: Option<String>, source: String },
    Canceled,
    Failed(String),
}

/// Tries [`super::ffmpeg::FFMPEG_WIN64_CANDIDATES`] in order until one
/// downloads, extracts and runs.
///
/// - `cancel` already set: `Canceled` before any request. `cancel` set during
///   a download (or between candidates): `Canceled`, the chain stops at once
///   and no further URL is requested.
/// - `<data_dir>/ffmpeg` is created. Each candidate downloads to
///   `<data_dir>/ffmpeg/download.zip`, extracts into
///   `<data_dir>/ffmpeg/extract` (cleared first), the first folder under it
///   that holds `bin/ffmpeg.exe` has that file moved to
///   [`downloaded_ffmpeg_path`], and the result is probed. Archive and extract
///   folder are removed after every attempt, success, failure or cancel.
/// - A candidate that fails to download (`Download failed (HTTP 404)`), to
///   extract (`Could not extract the ffmpeg archive`), lacks the binary
///   (`ffmpeg.exe not found in the downloaded archive`) or whose binary does
///   not run (`The downloaded ffmpeg did not run`) falls through to the next.
///   All failing is `Failed("Every ffmpeg download source failed:\n<url>:
///   <reason>\n...")` listing every candidate in order.
/// - `on_progress` gets the fraction of the candidate being downloaded; a
///   failed candidate's bytes never carry over to the next.
pub async fn download_ffmpeg<D: Downloader, E: Extractor, P: BinaryProbe>(
    _data_dir: &Path,
    _downloader: &D,
    _extractor: &E,
    _probe: &P,
    _on_progress: &mut (dyn FnMut(f64) + Send),
    _cancel: &AtomicBool,
) -> DownloadOutcome {
    todo!("download ffmpeg")
}

/// The renderer's reply to `trim:download-ffmpeg`: `{ "ok": true, "path":
/// "<string>", "version": "<string or null>", "source": "<url>" }`,
/// `{ "ok": false, "canceled": true }` or `{ "ok": false, "error": "<message>"
/// }`.
pub fn download_reply(_outcome: &DownloadOutcome) -> serde_json::Value {
    todo!("shape the download reply")
}

/// The renderer's reply to `trim:capability` once the NAS has been probed:
/// `{ ok: true, mode: "server", version }` when the NAS has ffmpeg, else
/// `{ ok: true, mode: "local", source: "custom"|"downloaded"|"path" }` when
/// this PC has one, else `{ ok: true, mode: "none" }`.
pub fn capability_reply(_server: &FfmpegProbe, _local: Option<&LocalFfmpeg>) -> serde_json::Value {
    todo!("shape the capability reply")
}
