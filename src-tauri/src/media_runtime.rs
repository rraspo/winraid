//! The media layer wired to the app: the `nas-stream` protocol handler over
//! the browse session pool, the thumbnail and video-still cache commands, the
//! media scan, the ffmpeg edits and the local ffmpeg. Every decision lives in
//! [`crate::media`]; this module only supplies the real sessions, processes,
//! downloads and events, and turns `{ args: [...] }` into calls.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tauri::http::{Request, Response};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio::io::AsyncReadExt;

use crate::browse::{BrowseState, Pool};
use crate::commands::{CommandError, ConfigStore};
use crate::config::validate_remote_path;
use crate::desktop::logger::LogLevel;
use crate::media::cors::with_cors;
use crate::media::discovery::{
    capability_reply, download_ffmpeg, download_reply, find_local_ffmpeg, BinaryProbe, Downloader, Extractor, FetchError,
    FfmpegSource, LocalFfmpeg,
};
use crate::media::edits::{
    parse_crop_request, parse_rotate_request, parse_trim_request, run_edit, EditEnv, EditPhase, EditProgress, EditRegistry,
    EditRequest, LocalEdit, RemoteUpload,
};
use crate::media::ffmpeg::{
    parse_ffmpeg_probe, parse_video_frame_rate, probe_ffmpeg_command, shell_from_args, stream_probe_args, FfmpegProbe, FFMPEG_WIN64_CANDIDATES,
};
use crate::media::ffmpeg_host::{exec_with_timeout, FfmpegHost, FfmpegRun, ProgressReader, ProgressSink, RunnerError};
use crate::media::frame_cache::{decode_ipc_bytes, frame_reply, load_video_frame, save_video_frame};
use crate::media::playability::{classify_stream_table, playability_reply};
use crate::media::scan::{MediaScans, ScanEvent};
use crate::media::stream::{MediaRequest, MediaService, MediaSessionProvider, MediaSource, MediaStat};
use crate::media::thumbs::{clear_thumb_cache, invalidate_file, thumb_cache_size};
use crate::remote::ssh::SshSession;
use crate::remote::{RemoteSession, SessionError};
use crate::shell;

const CONNECTION_UNAVAILABLE: &str = "Connection unavailable";
/// How long a version probe or a stream probe may take on the NAS.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Where the downloaded source and the local result of an edit are staged.
const WORK_FOLDER: &str = "winraid-trim";
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// The protocol: sessions from the browse pool
// ---------------------------------------------------------------------------

impl MediaSource for SshSession {
    async fn stat(&self, path: &str) -> Result<MediaStat, SessionError> {
        let attrs = <SshSession as RemoteSession>::stat(self, path).await?;
        Ok(MediaStat { size: attrs.size.unwrap_or(0) })
    }

    async fn read_range(&self, path: &str, start: u64, length: u64) -> Result<Vec<u8>, SessionError> {
        SshSession::read_range(self, path, start, length).await
    }
}

/// Hands the protocol the pooled session of a connection.
pub struct PoolMediaProvider {
    pool: Arc<Pool>,
}

impl MediaSessionProvider for PoolMediaProvider {
    type Source = SshSession;

    async fn source(&self, connection_id: &str) -> Option<Arc<SshSession>> {
        self.pool.get(connection_id).await.ok()
    }

    fn touch(&self, connection_id: &str) {
        self.pool.touch(connection_id);
    }
}

/// What the media commands share.
pub struct MediaState {
    service: Arc<MediaService<PoolMediaProvider>>,
    thumbs_dir: PathBuf,
    user_data: PathBuf,
    edits: EditRegistry,
    scans: MediaScans,
    /// What `ffmpeg -version` said on each NAS that has one.
    server_ffmpeg: Mutex<HashMap<String, FfmpegProbe>>,
    local_ffmpeg: Mutex<Option<LocalFfmpeg>>,
    /// Set while an ffmpeg download runs; setting it stops the download.
    download_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl MediaState {
    /// `user_data` is the Electron-compatible app data folder; thumbnails live
    /// in its `thumbs` folder.
    pub fn new(pool: Arc<Pool>, user_data: PathBuf) -> MediaState {
        let thumbs_dir = user_data.join("thumbs");
        MediaState {
            service: Arc::new(MediaService::new(Arc::new(PoolMediaProvider { pool }), thumbs_dir.clone())),
            thumbs_dir,
            user_data,
            edits: EditRegistry::default(),
            scans: MediaScans::default(),
            server_ffmpeg: Mutex::new(HashMap::new()),
            local_ffmpeg: Mutex::new(None),
            download_cancel: Mutex::new(None),
        }
    }
}

/// Answers one `nas-stream` request. Registered with
/// `register_asynchronous_uri_scheme_protocol`, so the work runs off the
/// webview's thread and the reply is sent when it is ready.
pub fn serve_protocol(app: AppHandle, request: Request<Vec<u8>>, respond: impl FnOnce(Response<Cow<'static, [u8]>>) + Send + 'static) {
    let Some(state) = app.try_state::<MediaState>() else {
        respond(plain(503, "Not ready"));
        return;
    };
    let service = state.service.clone();
    let media_request = MediaRequest {
        method: request.method().as_str().to_string(),
        uri_path: request.uri().path().to_string(),
        query: request.uri().query().map(str::to_string),
        range: request.headers().get("range").and_then(|value| value.to_str().ok()).map(str::to_string),
    };
    tauri::async_runtime::spawn(async move {
        let reply = service.handle(media_request).await;
        respond(into_response(reply));
    });
}

fn into_response(reply: crate::media::response::MediaResponse) -> Response<Cow<'static, [u8]>> {
    let mut builder = Response::builder().status(reply.status);
    for (name, value) in &reply.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(Cow::Owned(reply.body)).unwrap_or_else(|_| plain(500, "Internal Server Error"))
}

fn plain(status: u16, text: &str) -> Response<Cow<'static, [u8]>> {
    let reply = with_cors(crate::media::response::MediaResponse::new(status).with_body(text.as_bytes().to_vec()));
    let mut builder = Response::builder().status(status);
    for (name, value) in &reply.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(Cow::Owned(reply.body)).unwrap_or_else(|_| Response::new(Cow::Borrowed(&[][..])))
}

// ---------------------------------------------------------------------------
// ffmpeg on this PC
// ---------------------------------------------------------------------------

/// A local ffmpeg process per run.
pub struct LocalFfmpegHost {
    path: String,
}

fn local_command(path: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(path);
    command.stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

impl FfmpegHost for LocalFfmpegHost {
    async fn run(&self, args: &[String], on_progress: ProgressSink<'_>) -> Result<FfmpegRun, RunnerError> {
        let mut child = local_command(&self.path)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| RunnerError::Failed(format!("Could not start ffmpeg: {error}")))?;
        let Some(mut stderr) = child.stderr.take() else {
            return Err(RunnerError::Failed("Could not read ffmpeg's output".to_string()));
        };
        let mut collected: Vec<u8> = Vec::new();
        let mut reader = ProgressReader::default();
        let mut buffer = vec![0u8; 8192];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    collected.extend_from_slice(&buffer[..read]);
                    if reader.feed(&buffer[..read], on_progress).is_break() {
                        let _ = child.kill().await;
                        return Err(RunnerError::Canceled);
                    }
                }
            }
        }
        let status = child.wait().await.map_err(|error| RunnerError::Failed(error.to_string()))?;
        Ok(FfmpegRun { code: status.code().unwrap_or(-1), stderr: String::from_utf8_lossy(&collected).into_owned() })
    }

    async fn remove_file(&self, path: &str) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

/// `<path> -version`, read for `ffmpeg version`.
pub struct LocalProbe;

impl BinaryProbe for LocalProbe {
    async fn probe(&self, path: &str) -> FfmpegProbe {
        let run = local_command(path)
            .arg("-version")
            .stderr(std::process::Stdio::null())
            .output();
        match tokio::time::timeout(PROBE_TIMEOUT, run).await {
            Ok(Ok(output)) if output.status.success() => parse_ffmpeg_probe(&String::from_utf8_lossy(&output.stdout)),
            _ => FfmpegProbe { available: false, version: None },
        }
    }
}

/// Streams a URL into a file, following redirects.
pub struct HttpDownloader;

impl Downloader for HttpDownloader {
    async fn fetch(
        &self,
        url: &str,
        destination: &Path,
        on_progress: &mut (dyn FnMut(f64) + Send),
        cancel: &AtomicBool,
    ) -> Result<(), FetchError> {
        use tokio::io::AsyncWriteExt;
        let response = reqwest::get(url).await.map_err(|error| FetchError::Failed(error.to_string()))?;
        if !response.status().is_success() {
            return Err(FetchError::Failed(format!("Download failed (HTTP {})", response.status().as_u16())));
        }
        let total = response.content_length().filter(|length| *length > 0);
        let mut file = tokio::fs::File::create(destination).await.map_err(|error| FetchError::Failed(error.to_string()))?;
        let mut received = 0u64;
        let mut response = response;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(FetchError::Canceled);
            }
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    file.write_all(&chunk).await.map_err(|error| FetchError::Failed(error.to_string()))?;
                    received += chunk.len() as u64;
                    if let Some(total) = total {
                        on_progress((received as f64 / total as f64).min(1.0));
                    }
                }
                Ok(None) => break,
                Err(error) => return Err(FetchError::Failed(error.to_string())),
            }
        }
        file.flush().await.map_err(|error| FetchError::Failed(error.to_string()))
    }
}

/// Unpacks a zip into a folder, refusing entries that would leave it.
pub struct ZipExtractor;

impl Extractor for ZipExtractor {
    async fn extract(&self, archive: &Path, destination: &Path) -> Result<(), String> {
        let archive = archive.to_path_buf();
        let destination = destination.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(&archive).map_err(|error| error.to_string())?;
            let mut zip = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
            zip.extract(&destination).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

/// Uploads over the session's SFTP channel.
struct SessionUploader<'a>(&'a SshSession);

impl RemoteUpload for SessionUploader<'_> {
    async fn upload(&self, local: &Path, remote: &str) -> Result<(), SessionError> {
        self.0.upload_file(local, remote).await
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

static NULL: Value = Value::Null;

fn arg(args: &[Value], index: usize) -> &Value {
    args.get(index).unwrap_or(&NULL)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn failure(message: impl Into<String>) -> Value {
    json!({ "ok": false, "error": message.into() })
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or(0)
}

fn log(app: &AppHandle, level: LogLevel, message: &str) {
    shell::log(app, level, message);
}

fn is_sftp_connection(store: &ConfigStore, connection_id: &str) -> Result<bool, CommandError> {
    Ok(store.connection(connection_id)?.is_some_and(|record| record.get("type").and_then(Value::as_str) == Some("sftp")))
}

/// What `ffmpeg -version` says on the NAS. A positive answer is remembered; a
/// negative one is asked again next time (ffmpeg may have been installed).
async fn detect_server_ffmpeg(media: &MediaState, connection_id: &str, session: &SshSession) -> FfmpegProbe {
    if let Some(known) = media.server_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(connection_id) {
        return known.clone();
    }
    let probe = match exec_with_timeout(session, probe_ffmpeg_command(), PROBE_TIMEOUT).await {
        Ok(output) => parse_ffmpeg_probe(&format!("{}{}", output.stdout, output.stderr)),
        Err(_) => FfmpegProbe { available: false, version: None },
    };
    if probe.available {
        media.server_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(connection_id.to_string(), probe.clone());
    }
    probe
}

/// The ffmpeg on this PC: remembered, else searched for (the located path, the
/// downloaded copy, `PATH`).
async fn resolve_local_ffmpeg(media: &MediaState, store: &ConfigStore) -> Option<LocalFfmpeg> {
    if let Some(known) = media.local_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() {
        return Some(known);
    }
    let custom = store.get("trimFfmpegPath").and_then(|value| value.as_str().map(str::to_string));
    let found = find_local_ffmpeg(&media.user_data, custom.as_deref(), &LocalProbe, &|path| path.exists()).await;
    if let Some(local) = &found {
        *media.local_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(local.clone());
    }
    found
}

// ---------------------------------------------------------------------------
// Cache commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn cache_thumb_size(media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let directory = media.thumbs_dir.clone();
    let bytes = tokio::task::spawn_blocking(move || thumb_cache_size(&directory)).await.unwrap_or(0);
    Ok(json!({ "bytes": bytes }))
}

#[tauri::command]
pub async fn cache_clear_thumbs(media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let directory = media.thumbs_dir.clone();
    let cleared = tokio::task::spawn_blocking(move || clear_thumb_cache(&directory))
        .await
        .unwrap_or_else(|error| Err(error.to_string()));
    Ok(match cleared {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(error),
    })
}

#[tauri::command]
pub async fn cache_invalidate_file(args: Vec<Value>, media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let connection_id = text(arg(&args, 0));
    if connection_id.is_empty() {
        return Ok(failure("Invalid connection"));
    }
    if !validate_remote_path(arg(&args, 1)) {
        return Ok(failure("Invalid remote path"));
    }
    let (directory, connection_id, path) = (media.thumbs_dir.clone(), connection_id.to_string(), text(arg(&args, 1)).to_string());
    let _ = tokio::task::spawn_blocking(move || invalidate_file(&directory, &connection_id, &path)).await;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
pub async fn cache_video_frame_get(args: Vec<Value>, media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let connection_id = text(arg(&args, 0));
    if connection_id.is_empty() || !validate_remote_path(arg(&args, 1)) {
        return Ok(json!({ "hit": false }));
    }
    let (directory, connection_id, path) = (media.thumbs_dir.clone(), connection_id.to_string(), text(arg(&args, 1)).to_string());
    let modified = arg(&args, 2).as_f64();
    let loaded = tokio::task::spawn_blocking(move || load_video_frame(&directory, &connection_id, &path, modified)).await;
    Ok(loaded.map(|frame| frame_reply(&frame)).unwrap_or_else(|_| json!({ "hit": false })))
}

#[tauri::command]
pub async fn cache_video_frame_save(args: Vec<Value>, media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let connection_id = text(arg(&args, 0));
    if connection_id.is_empty() {
        return Ok(failure("Invalid connection"));
    }
    if !validate_remote_path(arg(&args, 1)) {
        return Ok(failure("Invalid remote path"));
    }
    let Some(bytes) = decode_ipc_bytes(arg(&args, 3)) else { return Ok(failure("Not a WebP image")) };
    let (directory, connection_id, path) = (media.thumbs_dir.clone(), connection_id.to_string(), text(arg(&args, 1)).to_string());
    let modified = arg(&args, 2).as_f64();
    let meta = arg(&args, 4).clone();
    let saved = tokio::task::spawn_blocking(move || save_video_frame(&directory, &connection_id, &path, modified, &bytes, &meta))
        .await
        .unwrap_or_else(|error| Err(error.to_string()));
    Ok(match saved {
        Ok(()) => json!({ "ok": true }),
        Err(error) => failure(error),
    })
}

// ---------------------------------------------------------------------------
// Media scan
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn remote_media_scan(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
) -> Result<Value, CommandError> {
    let connection_id = text(arg(&args, 0)).to_string();
    let session = if connection_id.trim().is_empty() { None } else { browse.pool.get(&connection_id).await.ok() };
    let recursive = arg(&args, 2).get("recursive").and_then(Value::as_bool);
    let started = std::time::Instant::now();
    let clock = move || started.elapsed().as_millis() as u64;
    let mut emit = |event: ScanEvent| {
        let (channel, payload) = event.to_event();
        let _ = app.emit(channel, payload);
    };
    Ok(media.scans.scan(&connection_id, session.as_deref(), text(arg(&args, 1)), recursive, &clock, &mut emit).await)
}

#[tauri::command]
pub fn remote_media_cancel(args: Vec<Value>, media: State<'_, MediaState>) -> Value {
    media.scans.cancel(text(arg(&args, 0)))
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// How much of a file's start the local ffmpeg reads to find its streams when
/// the NAS has no ffmpeg. A file that keeps its index at the end shows no
/// streams in it, which reads as "unknown".
const LOCAL_PROBE_BYTES: u64 = 8 * 1024 * 1024;

/// The stream table of a remote file: read by the NAS's ffmpeg, else by this
/// PC's ffmpeg over the file's first bytes. `None` without an SFTP
/// connection, a session or any ffmpeg.
async fn probe_stream_table(
    media: &MediaState,
    browse: &BrowseState,
    store: &ConfigStore,
    connection_id: &str,
    remote_path: &str,
) -> Result<Option<String>, String> {
    if !is_sftp_connection(store, connection_id).map_err(|error| error.message)? {
        return Ok(None);
    }
    let Ok(session) = browse.pool.get(connection_id).await else { return Ok(None) };
    if detect_server_ffmpeg(media, connection_id, &session).await.available {
        let line = shell_from_args(&stream_probe_args(remote_path)).map_err(|error| error.to_string())?;
        let output = exec_with_timeout(&*session, &format!("{line} 2>&1"), PROBE_TIMEOUT).await.map_err(|error| error.message)?;
        return Ok(Some(format!("{}{}", output.stdout, output.stderr)));
    }
    let Some(local) = resolve_local_ffmpeg(media, store).await else { return Ok(None) };
    let head = session.read_range(remote_path, 0, LOCAL_PROBE_BYTES).await.map_err(|error| error.message)?;
    let extension = remote_path.rsplit_once('.').map(|(_, extension)| format!(".{extension}")).unwrap_or_default();
    let sample = std::env::temp_dir().join(WORK_FOLDER).join(format!("probe-{}{extension}", now_ms()));
    if let Some(folder) = sample.parent() {
        let _ = tokio::fs::create_dir_all(folder).await;
    }
    tokio::fs::write(&sample, head).await.map_err(|error| error.to_string())?;
    let host = LocalFfmpegHost { path: local.path };
    let probed = host.run(&stream_probe_args(&sample.to_string_lossy()), &mut |_| ControlFlow::Continue(())).await;
    let _ = tokio::fs::remove_file(&sample).await;
    match probed {
        Ok(run) => Ok(Some(run.stderr)),
        Err(error) => Err(error.to_string()),
    }
}

#[tauri::command]
pub async fn remote_video_frame_rate(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    if !validate_remote_path(arg(&args, 1)) {
        return Ok(failure("Invalid remote path"));
    }
    let path = text(arg(&args, 1));
    match probe_stream_table(&media, &browse, &store, text(arg(&args, 0)), path).await {
        Ok(Some(table)) => Ok(json!({ "ok": true, "fps": parse_video_frame_rate(&table) })),
        Ok(None) => Ok(json!({ "ok": true, "fps": Value::Null })),
        Err(error) => {
            log(&app, LogLevel::Warn, &format!("Frame rate probe failed: {path} - {error}"));
            Ok(json!({ "ok": true, "fps": Value::Null }))
        }
    }
}

#[tauri::command]
pub async fn remote_media_playability(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    if !validate_remote_path(arg(&args, 1)) {
        return Ok(failure("Invalid remote path"));
    }
    let path = text(arg(&args, 1));
    match probe_stream_table(&media, &browse, &store, text(arg(&args, 0)), path).await {
        Ok(Some(table)) => Ok(playability_reply(&classify_stream_table(&table))),
        Ok(None) => Ok(json!({ "ok": true, "status": "unknown", "codec": Value::Null })),
        Err(error) => {
            log(&app, LogLevel::Warn, &format!("Playability probe failed: {path} - {error}"));
            Ok(json!({ "ok": true, "status": "unknown", "codec": Value::Null }))
        }
    }
}

// ---------------------------------------------------------------------------
// Edits: trim, rotate, crop
// ---------------------------------------------------------------------------

/// Lets a progress report through only when the phase or the whole percent
/// changed: a download reports on every chunk, and the renderer needs a few
/// hundred events at most.
#[derive(Default)]
struct ProgressThrottle {
    last: Option<(EditPhase, Option<u32>)>,
}

impl ProgressThrottle {
    fn should_emit(&mut self, progress: &EditProgress) -> bool {
        let current = (progress.phase, progress.fraction.map(|fraction| (fraction * 100.0) as u32));
        if self.last == Some(current) {
            return false;
        }
        self.last = Some(current);
        true
    }
}

#[allow(clippy::too_many_arguments)]
async fn edit(
    label: &str,
    parse: fn(&Value) -> Result<EditRequest, String>,
    args: Vec<Value>,
    app: AppHandle,
    browse: &BrowseState,
    media: &MediaState,
    store: &ConfigStore,
) -> Result<Value, CommandError> {
    let request = match parse(arg(&args, 1)) {
        Ok(request) => request,
        Err(message) => return Ok(failure(message)),
    };
    let connection_id = text(arg(&args, 0)).to_string();
    let Some(record) = store.connection(&connection_id)? else { return Ok(failure("Connection not found")) };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Ok(failure(format!("{label} is only available for SFTP connections")));
    }
    let Ok(session) = browse.pool.get(&connection_id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    let cancel = match media.edits.begin(&connection_id, &request.path) {
        Ok(flag) => flag,
        Err(message) => return Ok(failure(message)),
    };

    let server = detect_server_ffmpeg(media, &connection_id, &session).await;
    let local = if server.available { None } else { resolve_local_ffmpeg(media, store).await };
    let host = local.as_ref().map(|found| LocalFfmpegHost { path: found.path.clone() });
    let work_dir = std::env::temp_dir().join(WORK_FOLDER);
    let _ = std::fs::create_dir_all(&work_dir);
    let uploader = SessionUploader(&session);
    let clock: &(dyn Fn() -> i64 + Send + Sync) = &now_ms;
    let log_app = app.clone();
    let logger = move |level: LogLevel, message: &str| log(&log_app, level, message);

    let local_edit = match (&host, &local) {
        (Some(host), Some(found)) => Some(LocalEdit { host, version: found.version.clone(), work_dir: &work_dir }),
        _ => None,
    };
    let env = EditEnv {
        session: &*session,
        uploader: &uploader,
        server_ffmpeg: server,
        local: local_edit,
        now_ms: clock,
        log: &logger,
    };

    let label_for_log = format!("{label} [{connection_id}]: {}", request.path);
    log(&app, LogLevel::Info, &format!("{label} started - {label_for_log}"));
    let progress_app = app.clone();
    let progress_connection = connection_id.clone();
    let progress_path = request.path.clone();
    let mut throttle = ProgressThrottle::default();
    let mut on_progress = move |progress: EditProgress| {
        if cancel.load(Ordering::SeqCst) {
            return ControlFlow::Break(());
        }
        if !throttle.should_emit(&progress) {
            return ControlFlow::Continue(());
        }
        let phase = match progress.phase {
            EditPhase::Download => "download",
            EditPhase::Encode => "encode",
            EditPhase::Upload => "upload",
        };
        let _ = progress_app.emit(
            "edit:progress",
            json!({ "connectionId": progress_connection, "path": progress_path, "phase": phase, "fraction": progress.fraction }),
        );
        ControlFlow::Continue(())
    };
    let reply = run_edit(&env, &request, &mut on_progress).await;
    media.edits.finish(&connection_id, &request.path);

    match &reply {
        crate::media::edits::EditReply::Done { out_path, .. } => {
            log(&app, LogLevel::Info, &format!("{label} finished - {label_for_log} -> {out_path}"));
        }
        crate::media::edits::EditReply::Failed(error) => {
            log(&app, LogLevel::Error, &format!("{label} failed - {label_for_log}: {error}"));
        }
        crate::media::edits::EditReply::Canceled => {
            log(&app, LogLevel::Info, &format!("{label} canceled - {label_for_log}"));
        }
    }
    Ok(reply.to_json())
}

#[tauri::command]
pub async fn remote_trim_video(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    edit("Trim", parse_trim_request, args, app, &browse, &media, &store).await
}

#[tauri::command]
pub async fn remote_rotate_video(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    edit("Rotate", parse_rotate_request, args, app, &browse, &media, &store).await
}

#[tauri::command]
pub async fn remote_crop_video(
    args: Vec<Value>,
    app: AppHandle,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    edit("Crop", parse_crop_request, args, app, &browse, &media, &store).await
}

#[tauri::command]
pub fn remote_edit_cancel(args: Vec<Value>, media: State<'_, MediaState>) -> Value {
    json!({ "ok": media.edits.cancel(text(arg(&args, 0)), text(arg(&args, 1))) })
}

// ---------------------------------------------------------------------------
// ffmpeg capability, download and location
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn trim_capability(
    args: Vec<Value>,
    browse: State<'_, BrowseState>,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let connection_id = text(arg(&args, 0));
    let Some(record) = store.connection(connection_id)? else { return Ok(failure("Connection not found")) };
    if record.get("type").and_then(Value::as_str) != Some("sftp") {
        return Ok(failure("Trim is only available for SFTP connections"));
    }
    let Ok(session) = browse.pool.get(connection_id).await else { return Ok(failure(CONNECTION_UNAVAILABLE)) };
    let server = detect_server_ffmpeg(&media, connection_id, &session).await;
    let local = if server.available { None } else { resolve_local_ffmpeg(&media, &store).await };
    Ok(capability_reply(&server, local.as_ref()))
}

#[tauri::command]
pub async fn trim_download_ffmpeg(app: AppHandle, media: State<'_, MediaState>) -> Result<Value, CommandError> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut running = media.download_cancel.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if running.is_some() {
            return Ok(failure("An ffmpeg download is already running"));
        }
        *running = Some(cancel.clone());
    }
    let progress_app = app.clone();
    let mut on_progress = move |fraction: f64| {
        let _ = progress_app.emit("trim:download-progress", fraction);
    };
    let outcome = download_ffmpeg(&FFMPEG_WIN64_CANDIDATES, &media.user_data, &HttpDownloader, &ZipExtractor, &LocalProbe, &mut on_progress, &cancel).await;
    *media.download_cancel.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;

    match &outcome {
        crate::media::discovery::DownloadOutcome::Done { path, version, source } => {
            *media.local_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(LocalFfmpeg {
                path: path.to_string_lossy().into_owned(),
                source: FfmpegSource::Downloaded,
                version: version.clone(),
            });
            log(
                &app,
                LogLevel::Info,
                &format!("ffmpeg downloaded for local trims: {} ({}) from {source}", path.display(), version.as_deref().unwrap_or("unknown version")),
            );
        }
        crate::media::discovery::DownloadOutcome::Canceled => log(&app, LogLevel::Info, "ffmpeg download canceled"),
        crate::media::discovery::DownloadOutcome::Failed(error) => {
            log(&app, LogLevel::Error, &format!("ffmpeg download failed: {error}"));
        }
    }
    Ok(download_reply(&outcome))
}

#[tauri::command]
pub fn trim_cancel_ffmpeg_download(media: State<'_, MediaState>) -> Value {
    if let Some(flag) = media.download_cancel.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref() {
        flag.store(true, Ordering::SeqCst);
    }
    json!({ "ok": true })
}

#[tauri::command]
pub async fn trim_locate_ffmpeg(
    app: AppHandle,
    media: State<'_, MediaState>,
    store: State<'_, ConfigStore>,
) -> Result<Value, CommandError> {
    let picker = app.clone();
    let chosen = tokio::task::spawn_blocking(move || {
        picker.dialog().file().set_title("Locate ffmpeg").add_filter("ffmpeg", &["exe"]).blocking_pick_file()
    })
    .await
    .ok()
    .flatten();
    let Some(chosen) = chosen.and_then(|file| file.into_path().ok()) else { return Ok(json!({ "ok": true, "canceled": true })) };
    let chosen = chosen.to_string_lossy().into_owned();

    let probe = LocalProbe.probe(&chosen).await;
    if !probe.available {
        return Ok(failure("That file did not run as ffmpeg"));
    }
    if let Err(error) = store.set_backend("trimFfmpegPath", json!(chosen)) {
        return Ok(failure(error));
    }
    *media.local_ffmpeg.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(LocalFfmpeg { path: chosen.clone(), source: FfmpegSource::Custom, version: probe.version.clone() });
    log(&app, LogLevel::Info, &format!("ffmpeg located by user for local trims: {chosen} ({})", probe.version.as_deref().unwrap_or("unknown version")));
    Ok(json!({ "ok": true, "path": chosen, "version": probe.version }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(phase: EditPhase, fraction: Option<f64>) -> EditProgress {
        EditProgress { phase, fraction }
    }

    #[test]
    fn a_repeated_report_is_dropped_and_a_change_goes_through() {
        let mut throttle = ProgressThrottle::default();
        assert!(throttle.should_emit(&report(EditPhase::Download, None)));
        assert!(!throttle.should_emit(&report(EditPhase::Download, None)));
        assert!(throttle.should_emit(&report(EditPhase::Encode, Some(0.0))));
        assert!(!throttle.should_emit(&report(EditPhase::Encode, Some(0.004))));
        assert!(throttle.should_emit(&report(EditPhase::Encode, Some(0.5))));
        assert!(throttle.should_emit(&report(EditPhase::Upload, None)));
    }
}
