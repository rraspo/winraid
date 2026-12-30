//! The ffmpeg that runs on this PC when the NAS has none: finding it and
//! downloading it (`electron/ffmpeg-local.js`). The binary comes from, in
//! order: a path the user located (saved in config as `trimFfmpegPath`), a
//! copy this app downloaded into `<userData>/ffmpeg/ffmpeg.exe`, or the
//! system `PATH`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;

use super::ffmpeg::{FfmpegCandidate, FfmpegProbe};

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
pub fn downloaded_ffmpeg_path(data_dir: &Path) -> PathBuf {
    data_dir.join("ffmpeg").join("ffmpeg.exe")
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
pub fn candidates(data_dir: &Path, custom_path: Option<&str>) -> Vec<Candidate> {
    let mut list = Vec::new();
    if let Some(custom) = custom_path.filter(|path| !path.trim().is_empty()) {
        list.push(Candidate { path: custom.to_string(), source: FfmpegSource::Custom });
    }
    list.push(Candidate {
        path: downloaded_ffmpeg_path(data_dir).to_string_lossy().into_owned(),
        source: FfmpegSource::Downloaded,
    });
    list.push(Candidate { path: "ffmpeg".to_string(), source: FfmpegSource::Path });
    list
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
    data_dir: &Path,
    custom_path: Option<&str>,
    probe: &P,
    exists: &(dyn Fn(&Path) -> bool + Send + Sync),
) -> Option<LocalFfmpeg> {
    for candidate in candidates(data_dir, custom_path) {
        if candidate.source == FfmpegSource::Downloaded && !exists(Path::new(&candidate.path)) {
            continue;
        }
        let answer = probe.probe(&candidate.path).await;
        if answer.available {
            return Some(LocalFfmpeg { path: candidate.path, source: candidate.source, version: answer.version });
        }
    }
    None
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

/// Tries `sources` (the shipped list is
/// [`super::ffmpeg::FFMPEG_WIN64_CANDIDATES`]) in order until one downloads,
/// matches its pinned SHA-256, extracts and runs.
///
/// - A source without a well-formed pin is skipped without a request. An
///   archive whose digest differs from its pin fails that source before it is
///   unpacked (`The downloaded archive does not match its pinned checksum`).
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
    sources: &[FfmpegCandidate],
    data_dir: &Path,
    downloader: &D,
    extractor: &E,
    probe: &P,
    on_progress: &mut (dyn FnMut(f64) + Send),
    cancel: &AtomicBool,
) -> DownloadOutcome {
    if cancel.load(Ordering::SeqCst) {
        return DownloadOutcome::Canceled;
    }
    let folder = data_dir.join("ffmpeg");
    if let Err(error) = std::fs::create_dir_all(&folder) {
        return DownloadOutcome::Failed(error.to_string());
    }
    let archive = folder.join("download.zip");
    let extracted = folder.join("extract");

    let mut reasons: Vec<String> = Vec::new();
    for source in sources {
        let url = source.url;
        if !is_sha256_hex(source.sha256) {
            reasons.push(format!("{url}: No pinned checksum for this source"));
            continue;
        }
        if cancel.load(Ordering::SeqCst) {
            return DownloadOutcome::Canceled;
        }
        let attempt = try_candidate(source, data_dir, (&archive, &extracted), downloader, extractor, probe, on_progress, cancel).await;
        let _ = std::fs::remove_file(&archive);
        let _ = std::fs::remove_dir_all(&extracted);
        match attempt {
            Ok((path, version)) => return DownloadOutcome::Done { path, version, source: url.to_string() },
            Err(Attempt::Canceled) => return DownloadOutcome::Canceled,
            Err(Attempt::Failed(reason)) => reasons.push(format!("{url}: {reason}")),
        }
    }
    DownloadOutcome::Failed(format!("Every ffmpeg download source failed:\n{}", reasons.join("\n")))
}

enum Attempt {
    Canceled,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
async fn try_candidate<D: Downloader, E: Extractor, P: BinaryProbe>(
    source: &FfmpegCandidate,
    data_dir: &Path,
    (archive, extracted): (&Path, &Path),
    downloader: &D,
    extractor: &E,
    probe: &P,
    on_progress: &mut (dyn FnMut(f64) + Send),
    cancel: &AtomicBool,
) -> Result<(PathBuf, Option<String>), Attempt> {
    match downloader.fetch(source.url, archive, on_progress, cancel).await {
        Ok(()) => {}
        Err(FetchError::Canceled) => return Err(Attempt::Canceled),
        Err(FetchError::Failed(message)) => return Err(Attempt::Failed(message)),
    }
    let digest = file_sha256(archive).map_err(|error| Attempt::Failed(error.to_string()))?;
    if !digest.eq_ignore_ascii_case(source.sha256) {
        return Err(Attempt::Failed("The downloaded archive does not match its pinned checksum".to_string()));
    }
    let _ = std::fs::remove_dir_all(extracted);
    std::fs::create_dir_all(extracted).map_err(|error| Attempt::Failed(error.to_string()))?;
    extractor
        .extract(archive, extracted)
        .await
        .map_err(|_| Attempt::Failed("Could not extract the ffmpeg archive".to_string()))?;

    let binary = find_binary(extracted)
        .ok_or_else(|| Attempt::Failed("ffmpeg.exe not found in the downloaded archive".to_string()))?;
    let target = downloaded_ffmpeg_path(data_dir);
    let _ = std::fs::remove_file(&target);
    if std::fs::rename(&binary, &target).is_err() {
        std::fs::copy(&binary, &target).map_err(|error| Attempt::Failed(error.to_string()))?;
    }
    let answer = probe.probe(&target.to_string_lossy()).await;
    if !answer.available {
        let _ = std::fs::remove_file(&target);
        return Err(Attempt::Failed("The downloaded ffmpeg did not run".to_string()));
    }
    Ok((target, answer.version))
}

/// True for a 64-character hex string, the only shape a pin can take.
fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|character| character.is_ascii_hexdigit())
}

/// The lowercase hex SHA-256 of a file, read in blocks.
fn file_sha256(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The first folder directly under `extracted` that holds `bin/ffmpeg.exe`.
fn find_binary(extracted: &Path) -> Option<PathBuf> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(extracted)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    folders.into_iter().map(|folder| folder.join("bin").join("ffmpeg.exe")).find(|candidate| candidate.is_file())
}

/// The renderer's reply to `trim:download-ffmpeg`: `{ "ok": true, "path":
/// "<string>", "version": "<string or null>", "source": "<url>" }`,
/// `{ "ok": false, "canceled": true }` or `{ "ok": false, "error": "<message>"
/// }`.
pub fn download_reply(outcome: &DownloadOutcome) -> serde_json::Value {
    match outcome {
        DownloadOutcome::Done { path, version, source } => {
            json!({ "ok": true, "path": path.to_string_lossy(), "version": version, "source": source })
        }
        DownloadOutcome::Canceled => json!({ "ok": false, "canceled": true }),
        DownloadOutcome::Failed(error) => json!({ "ok": false, "error": error }),
    }
}

/// The renderer's reply to `trim:capability` once the NAS has been probed:
/// `{ ok: true, mode: "server", version }` when the NAS has ffmpeg, else
/// `{ ok: true, mode: "local", source: "custom"|"downloaded"|"path" }` when
/// this PC has one, else `{ ok: true, mode: "none" }`.
pub fn capability_reply(server: &FfmpegProbe, local: Option<&LocalFfmpeg>) -> serde_json::Value {
    if server.available {
        return json!({ "ok": true, "mode": "server", "version": server.version });
    }
    match local {
        Some(local) => json!({ "ok": true, "mode": "local", "source": local.source.as_str() }),
        None => json!({ "ok": true, "mode": "none" }),
    }
}
