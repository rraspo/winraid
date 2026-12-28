//! On-disk cache of one captured frame per remote video, plus the media facts
//! read off the same `<video>` element (`electron/video-frame-cache.js`). The
//! renderer decodes a video once, encodes the frame as WebP and hands it
//! here; every later visit shows that still instead of starting a decoder.
//! Keyed and freshness-checked like the image thumbnails.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// A frame larger than this is not a thumbnail and is refused (1 MiB itself
/// is accepted).
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Where a video's still and facts live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFramePaths {
    /// `thumbs/<connectionId>/video`
    pub dir: PathBuf,
    /// `<dir>/<sha256(remotePath)>.webp`
    pub image: PathBuf,
    /// `<dir>/<sha256(remotePath)>.json`
    pub meta: PathBuf,
}

pub fn video_frame_paths(_base_dir: &Path, _connection_id: &str, _remote_path: &str) -> VideoFramePaths {
    todo!("video frame cache paths")
}

/// Stores a still and its facts. Errors, with the message the renderer gets
/// as `{ ok: false, error }`:
///
/// - `Missing modified time`: `modified` is not a finite number (the frame
///   could never prove itself fresh, so it is not written).
/// - `Frame too large`: more than [`MAX_FRAME_BYTES`].
/// - `Not a WebP image`: not `RIFF....WEBP` with more than 12 bytes.
///
/// On success the facts file holds only `duration`, `width` and `height`, and
/// only those that are finite JSON numbers (a `null`, string or missing one is
/// dropped); the image's mtime is stamped with `modified`. The checks run
/// before anything is written. An I/O failure is an `Err` with its message.
pub fn save_video_frame(
    _base_dir: &Path,
    _connection_id: &str,
    _remote_path: &str,
    _modified: Option<f64>,
    _bytes: &[u8],
    _meta: &Value,
) -> Result<(), String> {
    todo!("save a video still")
}

#[derive(Debug, Clone, PartialEq)]
pub enum LoadedFrame {
    Miss,
    Hit { bytes: Vec<u8>, meta: Map<String, Value> },
}

/// The saved still when its stamped mtime equals `modified` (a miss for any
/// other value, none, or nothing saved). An unreadable or corrupt facts file
/// still hits, with empty facts.
pub fn load_video_frame(_base_dir: &Path, _connection_id: &str, _remote_path: &str, _modified: Option<f64>) -> LoadedFrame {
    todo!("load a video still")
}

/// Deletes the still and its facts; absent files are fine.
pub fn remove_video_frame(_base_dir: &Path, _connection_id: &str, _remote_path: &str) {
    todo!("remove a video still")
}

/// The renderer's byte array as it arrives over IPC. Tauri serialises
/// arguments as JSON, so a `Uint8Array` nested in the arguments arrives as
/// either an array of numbers 0..=255 or an object keyed `"0"`, `"1"`, ...
/// (what `JSON.stringify` makes of a typed array). Anything else, a number
/// out of range, a gap in the keys, a string, is `None`.
pub fn decode_ipc_bytes(_value: &Value) -> Option<Vec<u8>> {
    todo!("decode IPC bytes")
}

/// The reply of `cache:video-frame-get`: `{ "hit": false }` or `{ "hit":
/// true, "bytes": [numbers], "meta": {...} }`.
pub fn frame_reply(_loaded: &LoadedFrame) -> Value {
    todo!("shape the get reply")
}
