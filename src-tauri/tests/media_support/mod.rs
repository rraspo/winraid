//! Test support for the media acceptance tests: an in-memory remote source
//! for the protocol (with call logs, injected failures and a concurrency
//! meter), a scripted ffmpeg host, an in-memory uploader and image helpers.
//! Nothing here touches the network, a real NAS or a real ffmpeg.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Cursor;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use winraid_lib::media::ffmpeg_host::{FfmpegHost, FfmpegRun, ProgressSink, RunnerError};
use winraid_lib::media::stream::{MediaRequest, MediaSessionProvider, MediaSource, MediaStat};
use winraid_lib::remote::{RemoteSession, SessionError, SessionErrorKind};

pub const CONNECTION: &str = "conn1";

/// `["a", "b"]` as owned strings.
pub fn strs(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| part.to_string()).collect()
}

/// The lowercase hex SHA-256 of a remote path, as the cache file names use.
pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `n` bytes of a repeating, position-dependent pattern, so a slice of the
/// wrong offset never equals the expected one.
pub fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(pattern_byte_at).collect()
}

pub fn pattern_byte_at(index: usize) -> u8 {
    (index % 251) as u8
}

/// `encodeURIComponent` per path segment, as the renderer builds the URL.
pub fn encode_path(path: &str) -> String {
    path.split('/').map(encode_component).collect::<Vec<_>>().join("/")
}

pub fn encode_component(segment: &str) -> String {
    let mut out = String::new();
    for byte in segment.bytes() {
        let keep = byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte);
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A GET request for `remote_path` on [`CONNECTION`].
pub fn get(remote_path: &str) -> MediaRequest {
    MediaRequest {
        method: "GET".to_string(),
        uri_path: format!("/{CONNECTION}{}", encode_path(remote_path)),
        query: None,
        range: None,
    }
}

pub fn get_with_query(remote_path: &str, query: &str) -> MediaRequest {
    MediaRequest { query: Some(query.to_string()), ..get(remote_path) }
}

pub fn get_range(remote_path: &str, range: &str) -> MediaRequest {
    MediaRequest { range: Some(range.to_string()), ..get(remote_path) }
}

// ---------------------------------------------------------------------------
// The remote source
// ---------------------------------------------------------------------------

enum Content {
    Bytes(Vec<u8>),
    /// A file of this many bytes that is never stored: byte `i` is
    /// `pattern_byte_at(i)`.
    Virtual(u64),
}

#[derive(Default)]
struct SourceState {
    files: HashMap<String, Content>,
    stat_size_override: HashMap<String, u64>,
    stat_errors: HashMap<String, SessionError>,
    read_errors: HashMap<String, SessionError>,
}

/// An in-memory remote source recording every call.
pub struct FakeSource {
    state: Mutex<SourceState>,
    stats: Mutex<Vec<String>>,
    reads: Mutex<Vec<(String, u64, u64)>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    read_delay: Mutex<Duration>,
}

impl FakeSource {
    pub fn new() -> Arc<FakeSource> {
        Arc::new(FakeSource {
            state: Mutex::new(SourceState::default()),
            stats: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            read_delay: Mutex::new(Duration::ZERO),
        })
    }

    pub fn file(&self, path: &str, bytes: impl AsRef<[u8]>) -> &FakeSource {
        self.state.lock().unwrap().files.insert(path.to_string(), Content::Bytes(bytes.as_ref().to_vec()));
        self
    }

    /// A file of `size` bytes generated on read.
    pub fn big_file(&self, path: &str, size: u64) -> &FakeSource {
        self.state.lock().unwrap().files.insert(path.to_string(), Content::Virtual(size));
        self
    }

    pub fn remove(&self, path: &str) {
        self.state.lock().unwrap().files.remove(path);
    }

    /// `stat` reports `size` whatever the file holds now (the file shrank
    /// between the stat and the read).
    pub fn stat_reports(&self, path: &str, size: u64) -> &FakeSource {
        self.state.lock().unwrap().stat_size_override.insert(path.to_string(), size);
        self
    }

    pub fn fail_stat(&self, path: &str, error: SessionError) -> &FakeSource {
        self.state.lock().unwrap().stat_errors.insert(path.to_string(), error);
        self
    }

    pub fn fail_read(&self, path: &str, error: SessionError) -> &FakeSource {
        self.state.lock().unwrap().read_errors.insert(path.to_string(), error);
        self
    }

    /// Every read waits this long, so concurrent reads overlap.
    pub fn set_read_delay(&self, delay: Duration) {
        *self.read_delay.lock().unwrap() = delay;
    }

    pub fn stat_calls(&self) -> Vec<String> {
        self.stats.lock().unwrap().clone()
    }

    pub fn read_calls(&self) -> Vec<(String, u64, u64)> {
        self.reads.lock().unwrap().clone()
    }

    pub fn bytes_requested(&self) -> u64 {
        self.reads.lock().unwrap().iter().map(|(_, _, length)| *length).sum()
    }

    pub fn max_concurrent_reads(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

impl MediaSource for FakeSource {
    async fn stat(&self, path: &str) -> Result<MediaStat, SessionError> {
        self.stats.lock().unwrap().push(path.to_string());
        let state = self.state.lock().unwrap();
        if let Some(error) = state.stat_errors.get(path) {
            return Err(error.clone());
        }
        if let Some(size) = state.stat_size_override.get(path) {
            return Ok(MediaStat { size: *size });
        }
        match state.files.get(path) {
            Some(Content::Bytes(bytes)) => Ok(MediaStat { size: bytes.len() as u64 }),
            Some(Content::Virtual(size)) => Ok(MediaStat { size: *size }),
            None => Err(SessionError::new(SessionErrorKind::NoSuchFile, "No such file")),
        }
    }

    async fn read_range(&self, path: &str, start: u64, length: u64) -> Result<Vec<u8>, SessionError> {
        self.reads.lock().unwrap().push((path.to_string(), start, length));
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let delay = *self.read_delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let result = (|| {
            let state = self.state.lock().unwrap();
            if let Some(error) = state.read_errors.get(path) {
                return Err(error.clone());
            }
            match state.files.get(path) {
                Some(Content::Bytes(bytes)) => {
                    let from = (start as usize).min(bytes.len());
                    let to = (start.saturating_add(length) as usize).min(bytes.len());
                    Ok(bytes[from..to].to_vec())
                }
                Some(Content::Virtual(size)) => {
                    let to = start.saturating_add(length).min(*size);
                    Ok((start.min(*size)..to).map(|index| pattern_byte_at(index as usize)).collect())
                }
                None => Err(SessionError::new(SessionErrorKind::NoSuchFile, "No such file")),
            }
        })();
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }
}

/// Hands out one [`FakeSource`] for every connection id it knows.
pub struct FakeProvider {
    sources: Mutex<HashMap<String, Arc<FakeSource>>>,
    asked: Mutex<Vec<String>>,
    touched: Mutex<Vec<String>>,
}

impl FakeProvider {
    pub fn with(source: Arc<FakeSource>) -> Arc<FakeProvider> {
        let provider = FakeProvider::empty();
        provider.sources.lock().unwrap().insert(CONNECTION.to_string(), source);
        provider
    }

    pub fn empty() -> Arc<FakeProvider> {
        Arc::new(FakeProvider {
            sources: Mutex::new(HashMap::new()),
            asked: Mutex::new(Vec::new()),
            touched: Mutex::new(Vec::new()),
        })
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    pub fn touched(&self) -> Vec<String> {
        self.touched.lock().unwrap().clone()
    }
}

impl MediaSessionProvider for FakeProvider {
    type Source = FakeSource;

    async fn source(&self, connection_id: &str) -> Option<Arc<FakeSource>> {
        self.asked.lock().unwrap().push(connection_id.to_string());
        self.sources.lock().unwrap().get(connection_id).cloned()
    }

    fn touch(&self, connection_id: &str) {
        self.touched.lock().unwrap().push(connection_id.to_string());
    }
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// A `width` x `height` gradient encoded as `format`.
pub fn image_bytes(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let picture = image::RgbImage::from_fn(width, height, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(picture).write_to(&mut out, format).expect("encode test image");
    out.into_inner()
}

pub fn png(width: u32, height: u32) -> Vec<u8> {
    image_bytes(width, height, image::ImageFormat::Png)
}

/// The size of an encoded JPEG.
pub fn jpeg_dimensions(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a JPEG");
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).expect("decode JPEG");
    (decoded.width(), decoded.height())
}

/// "RIFF" <size> "WEBP" followed by `extra` bytes: the container header every
/// WebP starts with.
pub fn webp_stub(extra: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; 12 + extra];
    bytes[..4].copy_from_slice(b"RIFF");
    bytes[8..12].copy_from_slice(b"WEBP");
    bytes
}

/// The file's mtime in milliseconds since the epoch.
pub fn mtime_ms(path: &Path) -> f64 {
    let modified = std::fs::metadata(path).expect("metadata").modified().expect("mtime");
    modified.duration_since(std::time::UNIX_EPOCH).expect("after epoch").as_millis() as f64
}

// ---------------------------------------------------------------------------
// ffmpeg
// ---------------------------------------------------------------------------

pub fn run_ok(stderr: &str) -> Result<FfmpegRun, RunnerError> {
    Ok(FfmpegRun { code: 0, stderr: stderr.to_string() })
}

pub fn run_failed(stderr: &str) -> Result<FfmpegRun, RunnerError> {
    Ok(FfmpegRun { code: 1, stderr: stderr.to_string() })
}

/// ffmpeg printing its stream table and exiting non-zero, as a bare `-i` does.
pub fn run_probe(stderr: &str) -> Result<FfmpegRun, RunnerError> {
    Ok(FfmpegRun { code: 1, stderr: stderr.to_string() })
}

pub fn run_cannot_start(message: &str) -> Result<FfmpegRun, RunnerError> {
    Err(RunnerError::Failed(message.to_string()))
}

pub fn showinfo_line(index: usize, pts_time: f64, iskey: u8) -> String {
    format!("[Parsed_showinfo_0 @ 0x1] n: {index} pts_time:{pts_time} iskey:{iskey} type:I")
}

pub fn showinfo_frames(times: &[f64]) -> String {
    times.iter().enumerate().map(|(index, time)| showinfo_line(index, *time, 0)).collect::<Vec<_>>().join("\n")
}

/// A bare `-nostdin -i <input>`.
pub fn is_stream_probe(args: &[String]) -> bool {
    args.len() == 3 && args[0] == "-nostdin" && args[1] == "-i"
}

pub fn is_keyframe_probe(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "showinfo") && args.iter().any(|arg| arg == "-skip_frame")
}

pub fn is_frame_probe(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "showinfo") && !args.iter().any(|arg| arg == "-skip_frame")
}

pub fn is_probe(args: &[String]) -> bool {
    is_stream_probe(args) || is_keyframe_probe(args) || is_frame_probe(args)
}

pub fn arg_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let position = args.iter().position(|arg| arg == flag).unwrap_or_else(|| panic!("{flag} not in {args:?}"));
    &args[position + 1]
}

pub fn joined(args: &[String]) -> String {
    args.join(" ")
}

type Handler = Box<dyn Fn(&[String]) -> Result<FfmpegRun, RunnerError> + Send + Sync>;
type ProgressScript = Box<dyn Fn(&[String]) -> Vec<f64> + Send + Sync>;

/// An [`FfmpegHost`] that answers each run from a closure, records every
/// argument list and removal, and can report scripted progress.
pub struct ScriptedHost {
    handler: Handler,
    progress: ProgressScript,
    calls: Mutex<Vec<Vec<String>>>,
    removed: Mutex<Vec<String>>,
    canceled_runs: AtomicUsize,
}

impl ScriptedHost {
    pub fn new(handler: impl Fn(&[String]) -> Result<FfmpegRun, RunnerError> + Send + Sync + 'static) -> ScriptedHost {
        ScriptedHost {
            handler: Box::new(handler),
            progress: Box::new(|_| Vec::new()),
            calls: Mutex::new(Vec::new()),
            removed: Mutex::new(Vec::new()),
            canceled_runs: AtomicUsize::new(0),
        }
    }

    /// Seconds of progress each non-probe run reports before it finishes.
    pub fn with_progress(mut self, script: impl Fn(&[String]) -> Vec<f64> + Send + Sync + 'static) -> ScriptedHost {
        self.progress = Box::new(script);
        self
    }

    /// Every run, probes included, in order.
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    /// The runs that are neither frame, keyframe nor stream probes.
    pub fn cuts(&self) -> Vec<Vec<String>> {
        self.calls().into_iter().filter(|args| !is_probe(args)).collect()
    }

    pub fn removed(&self) -> Vec<String> {
        self.removed.lock().unwrap().clone()
    }

    /// How many runs were cut short by the progress sink.
    pub fn canceled_runs(&self) -> usize {
        self.canceled_runs.load(Ordering::SeqCst)
    }
}

impl FfmpegHost for ScriptedHost {
    async fn run(&self, args: &[String], on_progress: ProgressSink<'_>) -> Result<FfmpegRun, RunnerError> {
        self.calls.lock().unwrap().push(args.to_vec());
        if !is_probe(args) {
            for seconds in (self.progress)(args) {
                if on_progress(seconds).is_break() {
                    self.canceled_runs.fetch_add(1, Ordering::SeqCst);
                    return Err(RunnerError::Canceled);
                }
            }
        }
        (self.handler)(args)
    }

    async fn remove_file(&self, path: &str) {
        self.removed.lock().unwrap().push(path.to_string());
    }
}

/// Uploads into a [`FakeNas`](remote_common::FakeNas)-style session by
/// writing the local file's bytes with `write_file`.
pub struct NasUploader<S: RemoteSession> {
    pub session: Arc<S>,
    pub uploads: Mutex<Vec<(String, String)>>,
    pub fail_with: Mutex<Option<SessionError>>,
}

impl<S: RemoteSession> NasUploader<S> {
    pub fn new(session: Arc<S>) -> NasUploader<S> {
        NasUploader { session, uploads: Mutex::new(Vec::new()), fail_with: Mutex::new(None) }
    }
}

impl<S: RemoteSession> winraid_lib::media::edits::RemoteUpload for NasUploader<S> {
    async fn upload(&self, local: &Path, remote: &str) -> Result<(), SessionError> {
        if let Some(error) = self.fail_with.lock().unwrap().clone() {
            return Err(error);
        }
        let bytes = std::fs::read(local).map_err(|error| SessionError::new(SessionErrorKind::Other, error.to_string()))?;
        self.uploads.lock().unwrap().push((local.display().to_string(), remote.to_string()));
        self.session.write_file(remote, &bytes).await
    }
}

/// A session whose `exec` never answers, to exercise deadlines. Every other
/// call is a test bug.
pub struct HangingSession;

impl RemoteSession for HangingSession {
    async fn exec(&self, _command: &str) -> Result<winraid_lib::remote::ExecOutput, SessionError> {
        std::future::pending().await
    }

    async fn exec_streamed(
        &self,
        _command: &str,
        _on_stdout: winraid_lib::remote::session::ChunkFn<'_>,
    ) -> Result<i32, SessionError> {
        std::future::pending().await
    }

    async fn stat(&self, _path: &str) -> Result<winraid_lib::remote::FileAttrs, SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn read_dir(&self, _path: &str) -> Result<Vec<winraid_lib::remote::DirItem>, SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn read_dir_batched(
        &self,
        _path: &str,
        _on_batch: winraid_lib::remote::session::BatchFn<'_>,
    ) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn mkdir(&self, _path: &str) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn rmdir(&self, _path: &str) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn unlink(&self, _path: &str) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn rename(&self, _from: &str, _to: &str) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn read_file(&self, _path: &str) -> Result<Vec<u8>, SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn write_file(&self, _path: &str, _data: &[u8]) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn set_times(&self, _path: &str, _atime_secs: u64, _mtime_secs: u64) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }

    async fn download(
        &self,
        _remote_path: &str,
        _local_path: &Path,
        _on_progress: winraid_lib::remote::session::ProgressFn<'_>,
    ) -> Result<(), SessionError> {
        unimplemented!("HangingSession only hangs exec")
    }
}

/// A sink that keeps every fraction and never cancels.
pub fn collect_fractions(into: &mut Vec<f64>) -> impl FnMut(f64) -> ControlFlow<()> + Send + '_ {
    move |fraction| {
        into.push(fraction);
        ControlFlow::Continue(())
    }
}
