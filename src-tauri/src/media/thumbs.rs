//! The on-disk thumbnail and full-size caches under `<userData>/thumbs`. The
//! layout is the Electron build's, so a cache it wrote stays valid:
//!
//! ```text
//! thumbs/<connectionId>/<sha256(remotePath)>.jpg          240 px wide JPEG
//! thumbs/<connectionId>/full/<sha256(remotePath)><.ext>   the file as it is
//! thumbs/<connectionId>/video/<sha256(remotePath)>.webp   see frame_cache
//! thumbs/<connectionId>/video/<sha256(remotePath)>.json
//! ```
//!
//! `sha256(remotePath)` is the lowercase hex digest of the path's UTF-8
//! bytes. Freshness is the cache file's mtime stamped with the remote
//! file's modified time ([`super::freshness`]).

use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use image::imageops::FilterType;
use image::ImageReader;
use sha2::{Digest, Sha256};

use super::freshness::{cache_state_of, decide_cache_action, stamp_cache_mtime, CacheAction};

/// Width of a thumbnail in pixels; the height follows the aspect ratio.
pub const THUMB_WIDTH: u32 = 240;
/// JPEG quality of a thumbnail.
pub const THUMB_JPEG_QUALITY: u8 = 80;

/// The lowercase hex SHA-256 of a remote path's UTF-8 bytes: the cache file
/// name stem.
pub(crate) fn path_hash(remote_path: &str) -> String {
    Sha256::digest(remote_path.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `thumbs/<connectionId>/<sha256(remotePath)>.jpg`.
pub fn thumb_cache_path(base_dir: &Path, connection_id: &str, remote_path: &str) -> PathBuf {
    base_dir.join(connection_id).join(format!("{}.jpg", path_hash(remote_path)))
}

/// `thumbs/<connectionId>/full/<sha256(remotePath)><ext>`, `ext` as Node's
/// `path.extname` gives it: the last `.` of the last path segment and what
/// follows, case kept (`.JPG`), empty for no dot, a leading dot
/// (`.bashrc`) or a path ending in `/`. A trailing dot gives `.`.
pub fn full_cache_path(base_dir: &Path, connection_id: &str, remote_path: &str) -> PathBuf {
    let name = remote_path.rsplit('/').next().unwrap_or(remote_path);
    let extension = match name.rfind('.') {
        Some(index) if index > 0 && name != ".." => &name[index..],
        _ => "",
    };
    base_dir.join(connection_id).join("full").join(format!("{}{extension}", path_hash(remote_path)))
}

/// Decodes `bytes` (PNG, JPEG, GIF, WebP, BMP), resizes to
/// [`THUMB_WIDTH`] pixels wide keeping the aspect ratio (height rounded, at
/// least 1; a smaller image is scaled up too, as Electron's
/// `nativeImage.resize` did) and encodes JPEG at [`THUMB_JPEG_QUALITY`].
/// `None` when the bytes are not an image the decoder reads (SVG, a
/// truncated file, text).
pub fn make_thumbnail(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.decode().ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    let scaled_height = ((f64::from(height) * f64::from(THUMB_WIDTH) / f64::from(width)).round() as u32).max(1);
    let resized = decoded.resize_exact(THUMB_WIDTH, scaled_height, FilterType::Triangle).to_rgb8();
    let mut encoded = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, THUMB_JPEG_QUALITY).encode_image(&resized).ok()?;
    Some(encoded)
}

/// The cached bytes at `path` when the file is fresh for
/// `requested_modified` ([`super::freshness::decide_cache_action`]); `None`
/// on any doubt, an unreadable file included.
pub fn read_fresh(path: &Path, requested_modified: Option<f64>) -> Option<Vec<u8>> {
    if decide_cache_action(cache_state_of(path, requested_modified)) != CacheAction::Serve {
        return None;
    }
    std::fs::read(path).ok()
}

/// Writes `bytes` to `path`, creating its folder, and stamps the mtime with
/// `remote_modified` when there is one (without it the file is written but
/// can never be served: its mtime is "now"). Fails with the I/O error when the
/// folder or file cannot be written; the caller treats that as non-fatal.
/// A failed write leaves no partial file at `path`.
pub fn write_stamped(path: &Path, bytes: &[u8], remote_modified: Option<f64>) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cache path has no folder"))?;
    std::fs::create_dir_all(parent)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let staging = parent.join(format!(".{name}.{}.tmp", crate::remote::unique_id()));
    let written = std::fs::write(&staging, bytes)
        .and_then(|()| match remote_modified {
            Some(modified) => stamp_cache_mtime(&staging, modified),
            None => Ok(()),
        })
        .and_then(|()| std::fs::rename(&staging, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    written
}

/// Total size in bytes of every file under `base_dir`, folders walked
/// recursively; a missing folder or an unreadable entry counts 0
/// (`cache:thumb-size` replies `{ bytes }`).
pub fn thumb_cache_size(base_dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(base_dir) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(metadata) if metadata.is_dir() => thumb_cache_size(&entry.path()),
            Ok(metadata) => metadata.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Deletes the whole cache folder; a folder that is not there is success
/// (`cache:clear-thumbs` replies `{ ok: true }` or `{ ok: false, error }`).
pub fn clear_thumb_cache(base_dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(base_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Forgets everything cached for one remote file: its full-size copy, its
/// thumbnail and its video still with its facts. Files that are not there are
/// fine (`cache:invalidate-file`).
pub fn invalidate_file(base_dir: &Path, connection_id: &str, remote_path: &str) {
    let _ = std::fs::remove_file(thumb_cache_path(base_dir, connection_id, remote_path));
    let _ = std::fs::remove_file(full_cache_path(base_dir, connection_id, remote_path));
    super::frame_cache::remove_video_frame(base_dir, connection_id, remote_path);
}
