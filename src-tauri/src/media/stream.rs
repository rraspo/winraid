//! The `nas-stream` protocol: URL parsing, the source of remote bytes and the
//! service that turns one request into one reply (`serveNasStream` in
//! `electron/main.js`).

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::remote::{SessionError, SessionErrorKind};

use super::cors::{preflight_response, with_cors};
use super::mime::mime_for_path;
use super::range::{content_range, plan_body, BodyPlan};
use super::response::MediaResponse;
use super::thumbs::{full_cache_path, make_thumbnail, read_fresh, thumb_cache_path, write_stamped};

/// How many thumbnails are generated at once. A cache miss downloads the
/// whole image, so an unbounded burst (a big folder opening) would saturate
/// the SSH connection.
pub const THUMBNAIL_CONCURRENCY: usize = 4;

/// `Cache-Control` of every successful reply.
pub const CACHE_CONTROL: &str = "private, max-age=300";

/// What a request URL addresses.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamTarget {
    pub connection_id: String,
    /// The remote file, percent-decoded.
    pub remote_path: String,
    /// `thumb=1` was in the query.
    pub thumb: bool,
    /// The `v` parameter: the remote file's modified time in ms. `None` when
    /// absent, empty, or not a finite number (an empty `v` is not 0).
    pub requested_modified: Option<f64>,
    /// A `bust` parameter (any value, even empty) was in the query.
    pub bust: bool,
}

/// Why a URL cannot be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlError {
    /// No connection id, or a path that is not a valid remote path
    /// (`crate::config::validate_remote_path`: absolute, no NUL, no `..`).
    Invalid,
    /// A percent escape that is not valid UTF-8 or is cut short (`%`, `%zz`,
    /// `%ff`). Electron threw and answered 500; this is a client error.
    BadEncoding,
}

/// Parses the path and query of a protocol request URL.
///
/// `uri_path` is the URL's path, still percent-encoded, as Tauri hands it
/// over: `/<connectionId>/<remote/path>`. The first segment is the
/// connection id, decoded; the rest, decoded as a whole, is the remote path.
/// `query` is the part after `?` without it.
pub fn parse_stream_url(uri_path: &str, query: Option<&str>) -> Result<StreamTarget, UrlError> {
    let rest = uri_path.strip_prefix('/').ok_or(UrlError::Invalid)?;
    let (encoded_connection, encoded_path) = rest.split_once('/').ok_or(UrlError::Invalid)?;
    if encoded_connection.is_empty() {
        return Err(UrlError::Invalid);
    }
    let connection_id = percent_decode(encoded_connection).ok_or(UrlError::BadEncoding)?;
    let remote_path = format!("/{}", percent_decode(encoded_path).ok_or(UrlError::BadEncoding)?);
    if !is_safe_connection_id(&connection_id) || !crate::remote::is_valid_remote_path(&remote_path) {
        return Err(UrlError::Invalid);
    }
    let pairs: Vec<(&str, &str)> = query
        .unwrap_or_default()
        .split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .collect();
    let first_value = |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| *value);
    Ok(StreamTarget {
        connection_id,
        remote_path,
        thumb: first_value("thumb") == Some("1"),
        requested_modified: super::freshness::parse_requested_modified(query),
        bust: first_value("bust").is_some(),
    })
}

/// A connection id becomes a folder name in the cache, so anything that could
/// step out of it is refused.
fn is_safe_connection_id(connection_id: &str) -> bool {
    !connection_id.is_empty()
        && connection_id != "."
        && connection_id != ".."
        && connection_id.chars().all(|character| character.is_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

/// Decodes `%XX` escapes as UTF-8. `None` for a cut-short or non-hex escape
/// and for bytes that are not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push(high * 16 + low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// Facts about a remote file the protocol needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaStat {
    pub size: u64,
}

/// Where the bytes come from: the pooled SFTP session of a connection, or an
/// in-memory fake. Implemented for `SshSession` over its open SFTP channel.
pub trait MediaSource: Send + Sync {
    /// Size of the remote file (follows symlinks). `NoSuchFile` when it is
    /// gone.
    fn stat(&self, path: &str) -> impl Future<Output = Result<MediaStat, SessionError>> + Send;

    /// Up to `length` bytes starting at `start`. Fewer only when the file ends
    /// first (it shrank since the stat). `NoSuchFile` when the file vanished,
    /// `ChannelLost` when the connection dropped.
    fn read_range(
        &self,
        path: &str,
        start: u64,
        length: u64,
    ) -> impl Future<Output = Result<Vec<u8>, SessionError>> + Send;
}

/// Hands out the pooled source of a connection. `None` when the connection
/// does not exist or cannot be opened.
pub trait MediaSessionProvider: Send + Sync + 'static {
    type Source: MediaSource;

    fn source(&self, connection_id: &str) -> impl Future<Output = Option<Arc<Self::Source>>> + Send;

    /// Restarts the pool's idle clock for the connection.
    fn touch(&self, connection_id: &str);
}

/// One protocol request, reduced to what the service reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRequest {
    /// `GET`, `HEAD`, `OPTIONS` (any case).
    pub method: String,
    /// The URL path, still percent-encoded.
    pub uri_path: String,
    /// The URL query without the `?`.
    pub query: Option<String>,
    /// The `Range` header value.
    pub range: Option<String>,
}

/// Serves protocol requests from a connection's source and the on-disk
/// thumbnail cache under `thumbs_dir` (`<userData>/thumbs`).
pub struct MediaService<P: MediaSessionProvider> {
    provider: Arc<P>,
    thumbs_dir: PathBuf,
    thumbnail_slots: Semaphore,
}

impl<P: MediaSessionProvider> MediaService<P> {
    pub fn new(provider: Arc<P>, thumbs_dir: PathBuf) -> MediaService<P> {
        MediaService { provider, thumbs_dir, thumbnail_slots: Semaphore::new(THUMBNAIL_CONCURRENCY) }
    }

    /// Answers one request. Every reply, of every status, carries the CORS
    /// headers ([`super::cors::with_cors`]). Never panics and never returns
    /// an error: a failure is a status.
    ///
    /// Order of decisions:
    ///
    /// 1. `OPTIONS`: the preflight reply, the provider is never asked. A
    ///    method other than `GET`, `HEAD`, `OPTIONS`: 405 with
    ///    `Allow: GET, HEAD, OPTIONS`. `HEAD` is a `GET` with an empty body
    ///    and the same headers (`Content-Length` of the body a GET would
    ///    carry).
    /// 2. URL ([`parse_stream_url`]): `Invalid` and `BadEncoding` are 400
    ///    `Bad Request`.
    /// 3. A request without `Range` whose cache is fresh is answered from the
    ///    cache before the provider is asked at all, so a cached thumbnail
    ///    shows with the NAS offline and a grid of cached thumbnails costs no
    ///    stat. The thumbnail cache (`thumb=1` on an image, served as
    ///    `image/jpeg`) and the full-size cache (everything else, served with
    ///    the file's content type, `Content-Length`, `Accept-Ranges: bytes`
    ///    and `Cache-Control` ([`CACHE_CONTROL`])) follow
    ///    [`super::freshness::decide_cache_action`] with `v`. A `bust`
    ///    parameter deletes the cached full-size copy first, so it is never a
    ///    hit.
    /// 4. No source for the connection: 404 `Connection not found or
    ///    unavailable`. The pool is touched whenever a source was found.
    /// 5. `stat` fails (any error): 404 `File not found`.
    /// 6. A `Range` header (any file type, thumbnail or not): the
    ///    [`super::range::plan_body`] decides. 416 carries `Content-Range:
    ///    bytes */size`; 206 carries `Content-Type` ([`super::mime`]),
    ///    `Content-Length`, `Content-Range`, `Accept-Ranges: bytes` and
    ///    `Cache-Control`, and its body is exactly the planned bytes. A read
    ///    that comes back shorter than planned (the file shrank) is answered
    ///    with the bytes actually read and a `Content-Range`/`Content-Length`
    ///    that tell the truth; a read of nothing is a 500. Nothing is cached.
    /// 7. `thumb=1` on an image, no Range, cache miss: at most
    ///    [`THUMBNAIL_CONCURRENCY`] downloads run at once; the whole file is
    ///    read, stored as the full-size copy (stamped with `v` when present),
    ///    thumbnailed to 240 px wide JPEG quality 80 and stored (stamped), and
    ///    the JPEG is served. An image the decoder cannot read (SVG, garbage)
    ///    is served as it is with its own content type and no thumbnail is
    ///    stored.
    /// 8. Everything else without a Range, cache miss: the file is read whole
    ///    (up to [`super::range::MAX_FULL_BODY_BYTES`], beyond which the plan
    ///    is a 206 and nothing is cached), served 200 with `Content-Length`,
    ///    stored as the full-size copy (stamped with `v`) and, for an image
    ///    whose thumbnail is missing, thumbnailed too. The cache writes finish
    ///    before `handle` returns, and a cache that cannot be written
    ///    (read-only folder, disk full) never fails the reply or leaves a
    ///    partial file.
    /// 9. A `NoSuchFile` while reading is 404 `File not found`; any other
    ///    failure (a dropped connection included) is 500 `Internal Server
    ///    Error`. Neither writes a cache file.
    pub async fn handle(&self, request: MediaRequest) -> MediaResponse {
        with_cors(self.respond(request).await)
    }

    async fn respond(&self, request: MediaRequest) -> MediaResponse {
        let method = request.method.to_ascii_uppercase();
        match method.as_str() {
            "OPTIONS" => return preflight_response(),
            "GET" | "HEAD" => {}
            _ => return text_response(405, "Method Not Allowed").with_header("Allow", "GET, HEAD, OPTIONS"),
        }
        let mut response = self.serve(&request, method == "HEAD").await;
        if method == "HEAD" {
            response.body.clear();
        }
        response
    }

    /// Steps 2 to 9. `head` skips the reads whose bytes would be thrown away.
    async fn serve(&self, request: &MediaRequest, head: bool) -> MediaResponse {
        let Ok(target) = parse_stream_url(&request.uri_path, request.query.as_deref()) else {
            return text_response(400, "Bad Request");
        };
        let range = request.range.as_deref().map(str::trim).filter(|header| !header.is_empty());
        let content_type = mime_for_path(&target.remote_path);
        let wants_thumb = target.thumb && content_type.starts_with("image/");
        let paths = CachePaths {
            thumb: thumb_cache_path(&self.thumbs_dir, &target.connection_id, &target.remote_path),
            full: full_cache_path(&self.thumbs_dir, &target.connection_id, &target.remote_path),
        };
        let modified = target.requested_modified;

        if target.bust {
            let doomed = paths.clone();
            blocking(move || {
                let _ = std::fs::remove_file(doomed.full);
                let _ = std::fs::remove_file(doomed.thumb);
            })
            .await;
        }
        if range.is_none() {
            let cached_path = if wants_thumb { paths.thumb.clone() } else { paths.full.clone() };
            if let Some(Some(bytes)) = blocking(move || read_fresh(&cached_path, modified)).await {
                return if wants_thumb { thumbnail_response(bytes) } else { file_response(200, content_type, bytes.len() as u64, bytes) };
            }
        }

        let Some(source) = self.provider.source(&target.connection_id).await else {
            return text_response(404, "Connection not found or unavailable");
        };
        self.provider.touch(&target.connection_id);
        let remote = target.remote_path.as_str();
        let Ok(stat) = source.stat(remote).await else { return text_response(404, "File not found") };

        match plan_body(range, stat.size) {
            BodyPlan::Unsatisfiable { size } => {
                let plan = BodyPlan::Unsatisfiable { size };
                MediaResponse::new(416).with_header("Content-Range", content_range(&plan).unwrap_or_default())
            }
            BodyPlan::Partial { start, end, size } => {
                let planned = end - start + 1;
                let body = if head {
                    Vec::new()
                } else {
                    match source.read_range(remote, start, planned).await {
                        Ok(bytes) if bytes.is_empty() => return text_response(500, "Internal Server Error"),
                        Ok(bytes) => bytes,
                        Err(error) => return read_failure(&error),
                    }
                };
                let served = if head { planned } else { body.len() as u64 };
                let served_plan = BodyPlan::Partial { start, end: start + served - 1, size };
                file_response(206, content_type, served, body)
                    .with_header("Content-Range", content_range(&served_plan).unwrap_or_default())
            }
            BodyPlan::Full { size } => {
                if head && !wants_thumb {
                    return file_response(200, content_type, size, Vec::new());
                }
                let permit = if wants_thumb { self.thumbnail_slots.acquire().await.ok() } else { None };
                let downloaded = if size == 0 { Ok(Vec::new()) } else { source.read_range(remote, 0, size).await };
                drop(permit);
                let bytes = match downloaded {
                    Ok(bytes) if bytes.is_empty() && size > 0 => return text_response(500, "Internal Server Error"),
                    Ok(bytes) => bytes,
                    Err(error) => return read_failure(&error),
                };
                // A file that shrank, or one answered to an unreadable Range,
                // is served but never cached.
                let cacheable = range.is_none() && bytes.len() as u64 == size;
                let is_image = content_type.starts_with("image/");
                let (bytes, thumbnail) = blocking(move || store_and_thumbnail(bytes, is_image, wants_thumb, cacheable, modified, paths))
                    .await
                    .unwrap_or_default();
                match thumbnail.filter(|_| wants_thumb) {
                    Some(thumbnail) => thumbnail_response(thumbnail),
                    None => file_response(200, content_type, bytes.len() as u64, bytes),
                }
            }
        }
    }
}

#[derive(Clone)]
struct CachePaths {
    thumb: PathBuf,
    full: PathBuf,
}

/// Runs disk work off the async threads. `None` only if the task died.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

/// Writes the full-size copy and, for an image whose thumbnail is missing or
/// wanted, makes and writes the thumbnail. A failed cache write is dropped:
/// the reply never depends on it.
fn store_and_thumbnail(
    bytes: Vec<u8>,
    is_image: bool,
    thumbnail_wanted: bool,
    cacheable: bool,
    modified: Option<f64>,
    paths: CachePaths,
) -> (Vec<u8>, Option<Vec<u8>>) {
    if cacheable {
        let _ = write_stamped(&paths.full, &bytes, modified);
    }
    let thumbnail_missing = cacheable && read_fresh(&paths.thumb, modified).is_none();
    let thumbnail = if is_image && (thumbnail_wanted || thumbnail_missing) { make_thumbnail(&bytes) } else { None };
    if let (true, Some(thumbnail)) = (cacheable, &thumbnail) {
        let _ = write_stamped(&paths.thumb, thumbnail, modified);
    }
    (bytes, thumbnail)
}

fn text_response(status: u16, text: &str) -> MediaResponse {
    MediaResponse::new(status).with_header("Content-Type", "text/plain; charset=utf-8").with_body(text.as_bytes().to_vec())
}

fn file_response(status: u16, content_type: &str, length: u64, body: Vec<u8>) -> MediaResponse {
    MediaResponse::new(status)
        .with_header("Content-Type", content_type)
        .with_header("Content-Length", length.to_string())
        .with_header("Accept-Ranges", "bytes")
        .with_header("Cache-Control", CACHE_CONTROL)
        .with_body(body)
}

fn thumbnail_response(jpeg: Vec<u8>) -> MediaResponse {
    MediaResponse::new(200)
        .with_header("Content-Type", "image/jpeg")
        .with_header("Content-Length", jpeg.len().to_string())
        .with_header("Cache-Control", CACHE_CONTROL)
        .with_body(jpeg)
}

fn read_failure(error: &SessionError) -> MediaResponse {
    match error.kind {
        SessionErrorKind::NoSuchFile => text_response(404, "File not found"),
        _ => text_response(500, "Internal Server Error"),
    }
}
