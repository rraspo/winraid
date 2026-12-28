//! Media in the Tauri build: streaming remote files into the webview with
//! HTTP Range, thumbnails and the video-still cache, local and server-side
//! ffmpeg edits (trim, rotate, crop), ffmpeg discovery and download, and the
//! media scan. Ported from the `nas-stream` protocol handler in
//! `electron/main.js`, `nas-stream-cors.js`, `thumb-cache-freshness.js`,
//! `video-frame-cache.js`, `video-trim.js`, `video-rotate.js`,
//! `video-crop.js`, `ffmpeg-local.js` and `exec-helpers.js`.
//!
//! # The protocol
//!
//! The renderer addresses remote files through one custom scheme,
//! [`PROTOCOL_SCHEME`], registered with
//! `register_asynchronous_uri_scheme_protocol`. WebView2 serves a custom
//! scheme as `http://<scheme>.localhost/...`, and a hostname cannot carry the
//! connection id the way Electron's `nas-stream://<connId>/...` does (ids are
//! case-sensitive), so the id is the first path segment:
//!
//! ```text
//! Electron: nas-stream://<connectionId>/<remote/path>?thumb=1&v=<modified>
//! Tauri:    http://nas-stream.localhost/<connectionId>/<remote/path>?thumb=1&v=<modified>
//! ```
//!
//! Both halves are percent-encoded per segment (`encodeURIComponent`).
//! Query parameters keep their meaning: `thumb=1` asks for a 240 px JPEG,
//! `v` is the remote file's modified time in ms (the cache freshness proof),
//! `bust` (any value) discards the cached full-size copy first.
//!
//! Tauri answers a protocol request with one complete body, never a stream,
//! so a response is capped ([`range::MAX_WINDOW_BYTES`]): a ranged request
//! gets a shorter 206 than it asked for, which every media stack follows up
//! with the next range.
//!
//! # Layout
//!
//! - Pure decisions (range parsing, content types, CORS, cache freshness and
//!   paths, ffmpeg argument lists and output parsers, trim planning, codec
//!   playability) are plain functions, testable without a NAS or ffmpeg.
//! - Everything that touches the NAS is generic over [`stream::MediaSource`],
//!   [`crate::remote::RemoteSession`] or [`edits::RemoteUpload`], and every
//!   process that is spawned goes through [`ffmpeg_host::FfmpegHost`], so the
//!   acceptance tests run it against in-memory fakes.

pub mod cors;
pub mod crop;
pub mod discovery;
pub mod edits;
pub mod ffmpeg;
pub mod ffmpeg_host;
pub mod frame_cache;
pub mod freshness;
pub mod mime;
pub mod playability;
pub mod range;
pub mod response;
pub mod scan;
pub mod stream;
pub mod thumbs;
pub mod trim;

/// The custom protocol's scheme. Registered once, in `lib.rs`.
pub const PROTOCOL_SCHEME: &str = "nas-stream";

/// The origin the renderer uses for the protocol under WebView2.
pub const PROTOCOL_ORIGIN: &str = "http://nas-stream.localhost";

/// Every Tauri command this port answers (the snake_case of the IPC channel,
/// arguments as `{ args: [...] }`). Each must be in `commands::PORTED` and in
/// the renderer's generated manifest. Until it is ported it is answered with
/// `NOT_PORTED` by the invoke handler.
pub const COMMANDS: &[&str] = &[
    "cache_thumb_size",
    "cache_clear_thumbs",
    "cache_invalidate_file",
    "cache_video_frame_get",
    "cache_video_frame_save",
    "remote_media_scan",
    "remote_media_cancel",
    "remote_media_playability",
    "remote_video_frame_rate",
    "remote_trim_video",
    "remote_rotate_video",
    "remote_crop_video",
    "remote_edit_cancel",
    "trim_capability",
    "trim_download_ffmpeg",
    "trim_cancel_ffmpeg_download",
    "trim_locate_ffmpeg",
];

/// Events the backend emits to the renderer for these commands.
pub const EVENTS: &[&str] = &[
    "media:found",
    "media:done",
    "media:error",
    "trim:download-progress",
    "edit:progress",
];
