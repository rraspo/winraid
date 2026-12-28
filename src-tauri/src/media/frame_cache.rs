//! On-disk cache of one captured frame per remote video, plus the media facts
//! read off the same `<video>` element (`electron/video-frame-cache.js`). The
//! renderer decodes a video once, encodes the frame as WebP and hands it
//! here; every later visit shows that still instead of starting a decoder.
//! Keyed and freshness-checked like the image thumbnails.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::thumbs::{path_hash, read_fresh, write_stamped};

/// A frame larger than this is not a thumbnail and is refused (1 MiB itself
/// is accepted).
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// The facts kept beside a still, in this order.
const META_FIELDS: [&str; 3] = ["duration", "width", "height"];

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

pub fn video_frame_paths(base_dir: &Path, connection_id: &str, remote_path: &str) -> VideoFramePaths {
    let hash = path_hash(remote_path);
    let dir = base_dir.join(connection_id).join("video");
    VideoFramePaths { image: dir.join(format!("{hash}.webp")), meta: dir.join(format!("{hash}.json")), dir }
}

/// Only `duration`, `width` and `height`, and only as JSON numbers.
fn clean_meta(meta: &Value) -> Map<String, Value> {
    META_FIELDS
        .iter()
        .filter_map(|field| meta.get(*field).filter(|value| value.is_number()).map(|value| ((*field).to_string(), value.clone())))
        .collect()
}

fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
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
    base_dir: &Path,
    connection_id: &str,
    remote_path: &str,
    modified: Option<f64>,
    bytes: &[u8],
    meta: &Value,
) -> Result<(), String> {
    let Some(modified) = modified.filter(|modified| modified.is_finite()) else {
        return Err("Missing modified time".to_string());
    };
    if bytes.len() > MAX_FRAME_BYTES {
        return Err("Frame too large".to_string());
    }
    if !is_webp(bytes) {
        return Err("Not a WebP image".to_string());
    }
    let paths = video_frame_paths(base_dir, connection_id, remote_path);
    let facts = serde_json::to_vec(&clean_meta(meta)).map_err(|error| error.to_string())?;
    write_stamped(&paths.meta, &facts, None).map_err(|error| error.to_string())?;
    write_stamped(&paths.image, bytes, Some(modified)).map_err(|error| error.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub enum LoadedFrame {
    Miss,
    Hit { bytes: Vec<u8>, meta: Map<String, Value> },
}

/// The saved still when its stamped mtime equals `modified` (a miss for any
/// other value, none, or nothing saved). An unreadable or corrupt facts file
/// still hits, with empty facts.
pub fn load_video_frame(base_dir: &Path, connection_id: &str, remote_path: &str, modified: Option<f64>) -> LoadedFrame {
    let paths = video_frame_paths(base_dir, connection_id, remote_path);
    let Some(bytes) = read_fresh(&paths.image, modified.filter(|modified| modified.is_finite())) else {
        return LoadedFrame::Miss;
    };
    let meta = std::fs::read(&paths.meta)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .map(|parsed| clean_meta(&parsed))
        .unwrap_or_default();
    LoadedFrame::Hit { bytes, meta }
}

/// Deletes the still and its facts; absent files are fine.
pub fn remove_video_frame(base_dir: &Path, connection_id: &str, remote_path: &str) {
    let paths = video_frame_paths(base_dir, connection_id, remote_path);
    let _ = std::fs::remove_file(paths.image);
    let _ = std::fs::remove_file(paths.meta);
}

/// The renderer's byte array as it arrives over IPC. Tauri serialises
/// arguments as JSON, so a `Uint8Array` nested in the arguments arrives as
/// either an array of numbers 0..=255 or an object keyed `"0"`, `"1"`, ...
/// (what `JSON.stringify` makes of a typed array). Anything else, a number
/// out of range, a gap in the keys, a string, is `None`.
pub fn decode_ipc_bytes(value: &Value) -> Option<Vec<u8>> {
    let as_byte = |number: &Value| number.as_u64().and_then(|byte| u8::try_from(byte).ok());
    match value {
        Value::Array(numbers) => numbers.iter().map(as_byte).collect(),
        Value::Object(fields) => {
            let mut bytes: Vec<Option<u8>> = vec![None; fields.len()];
            for (key, number) in fields {
                let index: usize = key.parse().ok()?;
                *bytes.get_mut(index)? = Some(as_byte(number)?);
            }
            bytes.into_iter().collect()
        }
        _ => None,
    }
}

/// The reply of `cache:video-frame-get`: `{ "hit": false }` or `{ "hit":
/// true, "bytes": [numbers], "meta": {...} }`.
pub fn frame_reply(loaded: &LoadedFrame) -> Value {
    match loaded {
        LoadedFrame::Miss => json!({ "hit": false }),
        LoadedFrame::Hit { bytes, meta } => json!({ "hit": true, "bytes": bytes, "meta": meta }),
    }
}
