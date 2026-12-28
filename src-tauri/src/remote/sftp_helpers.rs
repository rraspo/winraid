//! Recursive SFTP walks: remove a tree, recreate a remote folder structure
//! locally, collect files for a download or backup, stream media files for
//! Play, and set timestamps. Mirrors `electron/sftp-helpers.js`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;

use super::listing::compare_names;
use super::path_guard::is_safe_local_segment;
use super::paths::join_remote;
use super::{DirItem, FileAttrs, RemoteError, RemoteSession, SessionError, SessionErrorKind, S_IFDIR, S_IFMT};

type WalkFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RemoteError>> + Send + 'a>>;

fn is_dir_attrs(attrs: &FileAttrs) -> bool {
    attrs.mode.unwrap_or(0) & S_IFMT == S_IFDIR
}

fn too_deep() -> RemoteError {
    RemoteError::Refused(too_deep_message(MAX_WALK_DEPTH))
}

fn rm_rf_at<'a, S: RemoteSession>(session: &'a S, path: String, depth: usize) -> WalkFuture<'a, ()> {
    Box::pin(async move {
        if depth > MAX_WALK_DEPTH {
            return Err(too_deep());
        }
        for item in session.read_dir(&path).await? {
            let child = join_remote(&path, &item.filename);
            if is_dir_attrs(&item.attrs) {
                rm_rf_at(session, child, depth + 1).await?;
            } else {
                session.unlink(&child).await?;
            }
        }
        session.rmdir(&path).await?;
        Ok(())
    })
}

fn walk_create_at<'a, S: RemoteSession>(
    session: &'a S,
    remote_path: String,
    local_path: PathBuf,
    depth: usize,
    created: &'a mut Vec<PathBuf>,
) -> WalkFuture<'a, ()> {
    Box::pin(async move {
        if depth > MAX_WALK_DEPTH {
            return Err(too_deep());
        }
        std::fs::create_dir_all(&local_path).map_err(|error| RemoteError::Refused(error.to_string()))?;
        created.push(local_path.clone());
        let items = session.read_dir(&remote_path).await?;
        for item in items {
            let name = &item.filename;
            if !is_dir_attrs(&item.attrs) || name.starts_with('.') || !is_safe_local_segment(name) {
                continue;
            }
            walk_create_at(session, join_remote(&remote_path, name), local_path.join(name), depth + 1, &mut *created)
                .await?;
        }
        Ok(())
    })
}

fn backup_walk_at<'a, S: RemoteSession>(
    session: &'a S,
    remote_path: String,
    rel_base: String,
    depth: usize,
    results: &'a mut Vec<WalkedFile>,
) -> WalkFuture<'a, ()> {
    Box::pin(async move {
        if depth > MAX_WALK_DEPTH {
            return Err(too_deep());
        }
        for item in session.read_dir(&remote_path).await? {
            if item.filename.starts_with('.') {
                continue;
            }
            let child_remote = join_remote(&remote_path, &item.filename);
            let child_rel =
                if rel_base.is_empty() { item.filename.clone() } else { format!("{rel_base}/{}", item.filename) };
            if is_dir_attrs(&item.attrs) {
                backup_walk_at(session, child_remote, child_rel, depth + 1, &mut *results).await?;
            } else {
                results.push(WalkedFile {
                    remote_path: child_remote,
                    size: item.attrs.size.unwrap_or(0),
                    mtime: item.attrs.mtime.unwrap_or(0),
                    rel_path: child_rel,
                });
            }
        }
        Ok(())
    })
}

/// How deep any recursive walk goes before refusing.
pub const MAX_WALK_DEPTH: usize = 50;

/// [`media_walk`] flushes its buffer once it holds this many files.
pub const MEDIA_FLUSH_SIZE: usize = 500;

/// [`media_walk`] flushes a non-empty buffer at the latest this many
/// milliseconds after the first file in it was found.
pub const MEDIA_FLUSH_MS: u64 = 100;

/// The message every walk fails or reports with past the depth limit.
pub fn too_deep_message(max_depth: usize) -> String {
    format!("Directory tree too deep (max {max_depth} levels)")
}

/// Removes `remote_path` and everything under it (`sftpRmRf`): each child
/// file unlinked, each child directory (by mode bits) removed recursively,
/// then the folder itself. Fails with `Refused(too_deep_message(50))` before
/// removing anything below a folder nested more than [`MAX_WALK_DEPTH`]
/// levels under `remote_path`; any session error stops the walk and fails.
pub async fn sftp_rm_rf<S: RemoteSession>(session: &S, remote_path: &str) -> Result<(), RemoteError> {
    rm_rf_at(session, remote_path.to_string(), 0).await
}

/// Recreates the folder structure under `remote_path` as local folders under
/// `local_path` (`remoteWalkCreate`), returning every local folder created,
/// `local_path` first. Dot-named folders are skipped, and so is any folder
/// whose name fails [`crate::remote::path_guard::is_safe_local_segment`], so
/// nothing is ever created outside `local_path`. Files are not copied. Fails
/// past [`MAX_WALK_DEPTH`] levels with `Refused(too_deep_message(50))`, and on
/// any readdir error with its message.
pub async fn remote_walk_create<S: RemoteSession>(
    session: &S,
    remote_path: &str,
    local_path: &Path,
) -> Result<Vec<PathBuf>, RemoteError> {
    let mut created = Vec::new();
    walk_create_at(session, remote_path.to_string(), local_path.to_path_buf(), 0, &mut created).await?;
    Ok(created)
}

/// One file found by [`backup_walk_remote`]: `{ remotePath, size, mtime,
/// relPath }` with `mtime` in seconds as SFTP reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WalkedFile {
    pub remote_path: String,
    pub size: u64,
    pub mtime: u64,
    pub rel_path: String,
}

/// Every file under `remote_path`, recursively, dot-names skipped
/// (`backupWalkRemote`). `rel_base` prefixes each `rel_path` (`""` for none):
/// `rel_base/child`, or just `child` when `rel_base` is empty. Fails past
/// [`MAX_WALK_DEPTH`] levels with `Refused(too_deep_message(50))` and on any
/// readdir error.
pub async fn backup_walk_remote<S: RemoteSession>(
    session: &S,
    remote_path: &str,
    rel_base: &str,
) -> Result<Vec<WalkedFile>, RemoteError> {
    let mut results = Vec::new();
    backup_walk_at(session, remote_path.to_string(), rel_base.to_string(), 0, &mut results).await?;
    Ok(results)
}

/// `"image"` or `"video"`, by extension as `src/utils/fileTypes.js` decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
}

/// The media kind of a file name by its last extension, case-insensitive:
/// jpg, jpeg, png, gif, webp, svg, bmp are images; mp4, m4v, webm, mov, mkv
/// are videos; anything else (no extension included) is `None`.
pub fn media_kind(name: &str) -> Option<MediaKind> {
    let extension = name.rfind('.').map(|dot| name[dot + 1..].to_lowercase())?;
    match extension.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" => Some(MediaKind::Image),
        "mp4" | "m4v" | "webm" | "mov" | "mkv" => Some(MediaKind::Video),
        _ => None,
    }
}

/// One media file found by [`media_walk`]: `{ path, size, mtime, type }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFile {
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    #[serde(rename = "type")]
    pub kind: MediaKind,
}

/// A folder [`media_walk`] could not read or would not enter: `{ path, msg,
/// code }`, `code` being the session error kind (none for the depth limit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkError {
    pub path: String,
    pub msg: String,
    pub code: Option<SessionErrorKind>,
}

/// How [`media_walk`] runs.
#[derive(Debug, Clone)]
pub struct MediaWalkOptions {
    pub recursive: bool,
    /// Folders read at once.
    pub concurrency: usize,
    pub max_depth: usize,
    /// Set to stop the walk: no new folder is read once it is set, and a walk
    /// started with it set reads nothing.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for MediaWalkOptions {
    /// `{ recursive: true, concurrency: 16, maxDepth: 50 }`, as the JS
    /// defaults.
    fn default() -> MediaWalkOptions {
        MediaWalkOptions { recursive: true, concurrency: 16, max_depth: MAX_WALK_DEPTH, cancel: None }
    }
}

/// Walks `root_path` breadth-first and streams every image and video file
/// (`mediaWalk`).
///
/// - Dot-names (files and folders) are skipped; each folder's entries are
///   visited in name order (as `localeCompare`), so emission order within a
///   folder matches the browser.
/// - Folders are read `concurrency` at a time. Without `recursive`,
///   subfolders are not read at all. A subfolder deeper than `max_depth` is
///   not read and is reported through `on_error` with
///   `too_deep_message(max_depth)` and no code; a folder that fails to read is
///   reported with its message and kind; the walk carries on either way.
/// - The very first file is emitted alone in its own batch at once; after
///   that files are buffered and flushed at [`MEDIA_FLUSH_SIZE`] files or
///   [`MEDIA_FLUSH_MS`] after the buffer started, and whatever is left is
///   flushed when the walk ends. No batch is ever empty.
pub async fn media_walk<S: RemoteSession>(
    session: &S,
    root_path: &str,
    options: MediaWalkOptions,
    on_batch: &mut (dyn FnMut(Vec<MediaFile>) + Send),
    on_error: &mut (dyn FnMut(WalkError) + Send),
) {
    let canceled = || options.cancel.as_ref().is_some_and(|flag| flag.load(AtomicOrdering::SeqCst));
    let concurrency = options.concurrency.max(1);
    let mut queue: std::collections::VecDeque<(String, usize)> = std::collections::VecDeque::new();
    queue.push_back((root_path.to_string(), 0));
    let mut in_flight = FuturesUnordered::new();
    let read = |path: String, depth: usize| async move {
        let result: Result<Vec<DirItem>, SessionError> = session.read_dir(&path).await;
        (path, depth, result)
    };

    let mut first_sent = false;
    let mut buffer: Vec<MediaFile> = Vec::new();
    let mut deadline: Option<tokio::time::Instant> = None;

    loop {
        if !canceled() {
            while in_flight.len() < concurrency {
                let Some((path, depth)) = queue.pop_front() else { break };
                in_flight.push(read(path, depth));
            }
        }
        if in_flight.is_empty() {
            break;
        }
        let finished = match deadline {
            Some(at) => tokio::select! {
                next = in_flight.next() => next,
                _ = tokio::time::sleep_until(at) => {
                    deadline = None;
                    if !buffer.is_empty() {
                        on_batch(std::mem::take(&mut buffer));
                    }
                    continue;
                }
            },
            None => in_flight.next().await,
        };
        let Some((dir_path, depth, result)) = finished else { break };
        let mut items = match result {
            Ok(items) => items,
            Err(error) => {
                on_error(WalkError { path: dir_path, msg: error.message, code: Some(error.kind) });
                continue;
            }
        };
        items.sort_by(|left, right| compare_names(&left.filename, &right.filename));
        for item in items {
            if item.filename.starts_with('.') {
                continue;
            }
            let child_path = join_remote(&dir_path, &item.filename);
            if is_dir_attrs(&item.attrs) {
                if !options.recursive {
                    continue;
                }
                let child_depth = depth + 1;
                if child_depth > options.max_depth {
                    on_error(WalkError { path: child_path, msg: too_deep_message(options.max_depth), code: None });
                    continue;
                }
                queue.push_back((child_path, child_depth));
                continue;
            }
            let Some(kind) = media_kind(&item.filename) else { continue };
            let file = MediaFile {
                path: child_path,
                size: item.attrs.size.unwrap_or(0),
                mtime: item.attrs.mtime.unwrap_or(0),
                kind,
            };
            if !first_sent {
                first_sent = true;
                on_batch(vec![file]);
                continue;
            }
            buffer.push(file);
            if buffer.len() >= MEDIA_FLUSH_SIZE {
                on_batch(std::mem::take(&mut buffer));
                deadline = None;
            } else if deadline.is_none() {
                deadline = Some(tokio::time::Instant::now() + Duration::from_millis(MEDIA_FLUSH_MS));
            }
        }
    }
    if !buffer.is_empty() {
        on_batch(buffer);
    }
}

/// Sets a remote file's access and modification times from milliseconds,
/// truncated to whole seconds (`setSftpTimestamps`). A session error fails
/// with its message.
pub async fn set_sftp_timestamps<S: RemoteSession>(
    session: &S,
    remote_path: &str,
    atime_ms: u64,
    mtime_ms: u64,
) -> Result<(), RemoteError> {
    session.set_times(remote_path, atime_ms / 1000, mtime_ms / 1000).await?;
    Ok(())
}
