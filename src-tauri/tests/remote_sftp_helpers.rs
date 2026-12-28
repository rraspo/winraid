//! Acceptance tests for the recursive SFTP walks, mirroring
//! `electron/sftp-helpers.test.js` (local folders are created for real in a
//! temp dir instead of mocking `mkdirSync`), plus the media-kind table from
//! `src/utils/fileTypes.js` and the unsafe-name cases a local checkout needs.

mod remote_common;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use remote_common::*;
use serde_json::json;
use winraid_lib::remote::sftp_helpers::{
    backup_walk_remote, media_kind, media_walk, remote_walk_create, set_sftp_timestamps, sftp_rm_rf, too_deep_message,
    MediaFile, MediaKind, MediaWalkOptions, WalkError, MAX_WALK_DEPTH, MEDIA_FLUSH_MS, MEDIA_FLUSH_SIZE,
};
use winraid_lib::remote::SessionErrorKind;

/// A chain of `levels` nested `sub` folders under `root`; returns the deepest.
fn nested_chain(nas: &FakeNas, root: &str, levels: usize) -> String {
    let mut path = root.to_string();
    for _ in 0..levels {
        path.push_str("/sub");
    }
    nas.dir(&path);
    path
}

async fn walk(nas: &FakeNas, root: &str, options: MediaWalkOptions) -> (Vec<Vec<MediaFile>>, Vec<WalkError>) {
    let mut batches = Vec::new();
    let mut errors = Vec::new();
    media_walk(nas, root, options, &mut |batch| batches.push(batch), &mut |error| errors.push(error)).await;
    (batches, errors)
}

fn paths(batches: &[Vec<MediaFile>]) -> Vec<String> {
    batches.iter().flatten().map(|file| file.path.clone()).collect()
}

#[test]
fn walk_limits_match_the_electron_build() {
    assert_eq!(MAX_WALK_DEPTH, 50);
    assert_eq!(MEDIA_FLUSH_SIZE, 500);
    assert_eq!(MEDIA_FLUSH_MS, 100);
    assert_eq!(too_deep_message(50), "Directory tree too deep (max 50 levels)");
    let defaults = MediaWalkOptions::default();
    assert!(defaults.recursive);
    assert_eq!((defaults.concurrency, defaults.max_depth), (16, 50));
    assert!(defaults.cancel.is_none());
}

// ---------------------------------------------------------------------------
// sftpRmRf
// ---------------------------------------------------------------------------

// 'deletes a flat directory'
#[tokio::test]
async fn rm_rf_deletes_a_flat_directory() {
    let nas = FakeNas::new();
    nas.file("/a/x.txt", "x");
    sftp_rm_rf(&*nas, "/a").await.unwrap();
    assert!(nas.calls().contains(&"unlink /a/x.txt".to_string()));
    assert!(nas.calls().contains(&"rmdir /a".to_string()));
    assert!(!nas.exists("/a"));
}

// 'rejects when depth exceeds maxDepth'
#[tokio::test]
async fn rm_rf_rejects_when_depth_exceeds_max_depth() {
    let nas = FakeNas::new();
    nested_chain(&nas, "/a", 52);
    let error = sftp_rm_rf(&*nas, "/a").await.unwrap_err();
    assert!(error.to_string().contains("Directory tree too deep"), "{error}");
    assert!(nas.exists("/a"));
    assert!(nas.calls_of("rmdir").is_empty());
}

#[tokio::test]
async fn rm_rf_removes_nested_folders_and_stops_on_a_server_error() {
    let nas = FakeNas::new();
    nas.file("/a/one.txt", "1").file("/a/b/two.txt", "2").file("/a/b/c/three.txt", "3");
    sftp_rm_rf(&*nas, "/a").await.unwrap();
    assert!(nas.paths().iter().all(|path| !path.starts_with("/a")), "{:?}", nas.paths());

    let locked = FakeNas::new();
    locked.file("/a/b/two.txt", "2").fail(Op::Unlink, "/a/b/two.txt", permission_denied());
    assert_eq!(sftp_rm_rf(&*locked, "/a").await.unwrap_err().to_string(), "Permission denied");
    assert!(locked.exists("/a/b/two.txt"));
}

// ---------------------------------------------------------------------------
// backupWalkRemote
// ---------------------------------------------------------------------------

// 'collects file entries from a flat directory'
#[tokio::test]
async fn backup_walk_collects_file_entries_from_a_flat_directory() {
    let nas = FakeNas::new();
    nas.file("/src/photo.jpg", vec![0u8; 100]);
    let files = backup_walk_remote(&*nas, "/src", "").await.unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].remote_path, "/src/photo.jpg");
    assert_eq!(files[0].rel_path, "photo.jpg");
    assert_eq!(files[0].size, 100);
}

// 'rejects when depth exceeds maxDepth'
#[tokio::test]
async fn backup_walk_rejects_when_depth_exceeds_max_depth() {
    let nas = FakeNas::new();
    nested_chain(&nas, "/src", 52);
    let error = backup_walk_remote(&*nas, "/src", "").await.unwrap_err();
    assert!(error.to_string().contains("Directory tree too deep"), "{error}");
}

#[tokio::test]
async fn backup_walk_prefixes_relative_paths_and_skips_dot_names() {
    let nas = FakeNas::new();
    nas.file_with("/src/a.jpg", "aa", 7).file("/src/trip/b.jpg", "bbb").file("/src/.hidden/c.jpg", "c").file("/src/.dot", "d");
    let mut files = backup_walk_remote(&*nas, "/src", "photos").await.unwrap();
    files.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    let rel: Vec<&str> = files.iter().map(|file| file.rel_path.as_str()).collect();
    assert_eq!(rel, ["photos/a.jpg", "photos/trip/b.jpg"]);
    assert_eq!(
        serde_json::to_value(&files[0]).unwrap(),
        json!({ "remotePath": "/src/a.jpg", "size": 2, "mtime": 7, "relPath": "photos/a.jpg" })
    );
}

// ---------------------------------------------------------------------------
// remoteWalkCreate
// ---------------------------------------------------------------------------

// 'creates local directory and recurses into subdirectories'
#[tokio::test]
async fn walk_create_creates_the_local_directory_and_recurses() {
    let nas = FakeNas::new();
    nas.file("/src/sub/file.txt", "x");
    let temp = tempfile::tempdir().unwrap();
    let local = temp.path().join("local");

    let created = remote_walk_create(&*nas, "/src", &local).await.unwrap();

    assert!(created.contains(&local));
    assert!(created.contains(&local.join("sub")));
    assert_eq!(created[0], local);
    assert!(local.join("sub").is_dir());
    assert!(!local.join("sub").join("file.txt").exists(), "files are not copied");
}

// 'skips dot-file directories'
#[tokio::test]
async fn walk_create_skips_dot_directories() {
    let nas = FakeNas::new();
    nas.dir("/src/.hidden").file("/src/visible.txt", "v");
    let temp = tempfile::tempdir().unwrap();
    let local = temp.path().join("local");
    remote_walk_create(&*nas, "/src", &local).await.unwrap();
    assert!(!nas.calls().contains(&"readdir /src/.hidden".to_string()));
    assert!(!local.join(".hidden").exists());
}

// 'rejects when depth exceeds maxDepth'
#[tokio::test]
async fn walk_create_rejects_when_depth_exceeds_max_depth() {
    let nas = FakeNas::new();
    nested_chain(&nas, "/src", 52);
    let temp = tempfile::tempdir().unwrap();
    let error = remote_walk_create(&*nas, "/src", &temp.path().join("local")).await.unwrap_err();
    assert!(error.to_string().contains("Directory tree too deep"), "{error}");
}

// 'propagates readdir errors'
#[tokio::test]
async fn walk_create_propagates_readdir_errors() {
    let nas = FakeNas::new();
    nas.dir("/src").fail(Op::ReadDir, "/src", session_error(SessionErrorKind::PermissionDenied, "permission denied"));
    let temp = tempfile::tempdir().unwrap();
    let error = remote_walk_create(&*nas, "/src", &temp.path().join("local")).await.unwrap_err();
    assert!(error.to_string().contains("permission denied"), "{error}");
}

#[tokio::test]
async fn walk_create_never_creates_anything_outside_the_local_folder() {
    let nas = FakeNas::new();
    nas.dir("/src/..\\..\\evil").dir("/src/C:evil").dir("/src/ok:no").dir("/src/fine");
    let temp = tempfile::tempdir().unwrap();
    let local = temp.path().join("box").join("local");

    let created = remote_walk_create(&*nas, "/src", &local).await.unwrap();

    assert_eq!(created, vec![local.clone(), local.join("fine")]);
    let outside: Vec<String> = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(outside, ["box"], "something was created beside the destination");
    let inside: Vec<String> =
        std::fs::read_dir(&local).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(inside, ["fine"]);
}

// ---------------------------------------------------------------------------
// mediaWalk
// ---------------------------------------------------------------------------

// 'emits files in alphabetic order within a directory, matching browse-view sort'
#[tokio::test]
async fn media_walk_emits_files_in_alphabetic_order_within_a_directory() {
    let nas = FakeNas::new();
    nas.file("/m/c.jpg", "c").file("/m/a.jpg", "a").file("/m/b.jpg", "b");
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    assert_eq!(paths(&batches), ["/m/a.jpg", "/m/b.jpg", "/m/c.jpg"]);
}

// 'emits image and video files and skips non-media'
#[tokio::test]
async fn media_walk_emits_image_and_video_files_and_skips_non_media() {
    let nas = FakeNas::new();
    nas.file("/m/a.jpg", "a").file("/m/b.mp4", "b").file("/m/c.pdf", "c").file("/m/d.txt", "d");
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    let found = paths(&batches);
    assert!(found.contains(&"/m/a.jpg".to_string()));
    assert!(found.contains(&"/m/b.mp4".to_string()));
    assert!(!found.contains(&"/m/c.pdf".to_string()));
    assert!(!found.contains(&"/m/d.txt".to_string()));
}

// 'recurses into subdirectories when recursive=true'
#[tokio::test]
async fn media_walk_recurses_into_subdirectories() {
    let nas = FakeNas::new();
    nas.file("/m/top.jpg", "t").file("/m/sub/inner.png", "i").file("/m/sub/deep/bottom.mp4", "b");
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    let mut found = paths(&batches);
    found.sort();
    assert_eq!(found, ["/m/sub/deep/bottom.mp4", "/m/sub/inner.png", "/m/top.jpg"]);
}

// 'does NOT recurse when recursive=false'
#[tokio::test]
async fn media_walk_does_not_recurse_when_not_recursive() {
    let nas = FakeNas::new();
    nas.dir("/m/sub").file("/m/top.jpg", "t").file("/m/sub/inner.png", "i");
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions { recursive: false, ..MediaWalkOptions::default() }).await;
    assert_eq!(paths(&batches), ["/m/top.jpg"]);
    assert!(!nas.calls().contains(&"readdir /m/sub".to_string()));
}

// 'stops immediately when signal is already aborted before walk starts'
#[tokio::test]
async fn media_walk_stops_immediately_when_already_canceled() {
    let nas = FakeNas::new();
    nas.file("/m/a.jpg", "a");
    let options = MediaWalkOptions { cancel: Some(Arc::new(AtomicBool::new(true))), ..MediaWalkOptions::default() };
    let (batches, _) = walk(&nas, "/m", options).await;
    assert!(batches.is_empty());
    assert!(nas.calls_of("readdir").is_empty());
}

// 'calls onError for a directory that fails readdir and continues walking'
#[tokio::test]
async fn media_walk_reports_a_folder_that_fails_and_continues() {
    let nas = FakeNas::new();
    nas.dir("/m/bad").file("/m/ok/inside.png", "i").file("/m/top.jpg", "t");
    nas.fail(Op::ReadDir, "/m/bad", session_error(SessionErrorKind::PermissionDenied, "permission denied"));

    let (batches, errors) = walk(&nas, "/m", MediaWalkOptions::default()).await;

    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].path, "/m/bad");
    assert!(errors[0].msg.contains("permission denied"));
    assert_eq!(errors[0].code, Some(SessionErrorKind::PermissionDenied));
    let mut found = paths(&batches);
    found.sort();
    assert_eq!(found, ["/m/ok/inside.png", "/m/top.jpg"]);
}

// 'first batch is exactly 1 item (immediate emit) and rest are buffered'
#[tokio::test]
async fn media_walk_first_batch_is_exactly_one_item_and_the_rest_are_buffered() {
    let nas = FakeNas::new();
    for index in 0..25 {
        nas.file(&format!("/m/img{index}.jpg"), "x");
    }
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    assert_eq!(batches[0].len(), 1);
    assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 25);
    assert!(batches[1..].iter().all(|batch| batch.len() <= 500));
}

// 'emits entries with { path, size, mtime, type } shape with correct values'
#[tokio::test]
async fn media_walk_emits_entries_with_the_path_size_mtime_type_shape() {
    let nas = FakeNas::new();
    nas.file_sized("/m/pic.jpg", 1234, 999).file_sized("/m/clip.mp4", 5555, 42);
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    let all: Vec<&MediaFile> = batches.iter().flatten().collect();
    let pic = all.iter().find(|file| file.path == "/m/pic.jpg").unwrap();
    let clip = all.iter().find(|file| file.path == "/m/clip.mp4").unwrap();
    assert_eq!(**pic, MediaFile { path: "/m/pic.jpg".into(), size: 1234, mtime: 999, kind: MediaKind::Image });
    assert_eq!(**clip, MediaFile { path: "/m/clip.mp4".into(), size: 5555, mtime: 42, kind: MediaKind::Video });
    assert_eq!(serde_json::to_value(*pic).unwrap(), json!({ "path": "/m/pic.jpg", "size": 1234, "mtime": 999, "type": "image" }));
}

// 'skips dot-files (both directories and files starting with .)'
#[tokio::test]
async fn media_walk_skips_dot_files_and_dot_directories() {
    let nas = FakeNas::new();
    nas.file("/m/.hidden.jpg", "h").file("/m/.hiddenDir/inside.jpg", "i").file("/m/visible.png", "v");
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    assert_eq!(paths(&batches), ["/m/visible.png"]);
    assert!(!nas.calls().contains(&"readdir /m/.hiddenDir".to_string()));
}

// 'calls onError and continues walking when tree is deeper than maxDepth'
#[tokio::test]
async fn media_walk_reports_too_deep_and_continues() {
    let nas = FakeNas::new();
    let mut path = "/m".to_string();
    for index in 0..6 {
        nas.file(&format!("{path}/file{index}.jpg"), "x");
        path.push_str("/sub");
    }
    nas.file(&format!("{path}/deepest.jpg"), "x");

    let (batches, errors) = walk(&nas, "/m", MediaWalkOptions { max_depth: 4, ..MediaWalkOptions::default() }).await;

    assert!(!errors.is_empty());
    let too_deep = errors.iter().find(|error| error.msg.to_lowercase().contains("too deep")).expect("a too-deep error");
    assert!(too_deep.msg.contains("max 4 levels"));
    assert_eq!(too_deep.code, None);
    assert!(paths(&batches).contains(&"/m/file0.jpg".to_string()));
    assert!(!paths(&batches).contains(&format!("{path}/deepest.jpg")));
}

#[tokio::test]
async fn media_walk_never_emits_an_empty_batch_and_emits_nothing_for_an_empty_tree() {
    let nas = FakeNas::new();
    nas.dir("/m/empty").file("/m/notes.txt", "n");
    let (batches, errors) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    assert!(batches.is_empty());
    assert!(errors.is_empty());
}

#[tokio::test]
async fn media_walk_flushes_large_folders_in_batches_of_at_most_500() {
    let nas = FakeNas::new();
    for index in 0..1_203 {
        nas.file(&format!("/m/clip{index:04}.mp4"), "");
    }
    let (batches, _) = walk(&nas, "/m", MediaWalkOptions::default()).await;
    assert_eq!(batches[0].len(), 1);
    assert!(batches.iter().all(|batch| !batch.is_empty() && batch.len() <= 500));
    assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 1_203);
}

#[test]
fn media_kind_follows_the_renderer_extension_table() {
    for image in ["a.jpg", "a.JPEG", "a.png", "a.gif", "a.webp", "a.svg", "a.bmp", "my.photo.Jpg"] {
        assert_eq!(media_kind(image), Some(MediaKind::Image), "{image}");
    }
    for video in ["a.mp4", "a.M4V", "a.webm", "a.mov", "a.mkv"] {
        assert_eq!(media_kind(video), Some(MediaKind::Video), "{video}");
    }
    for other in ["a.pdf", "a.mp3", "a.avi", "noext", "a.jpg.txt", "a.tar.gz", ""] {
        assert_eq!(media_kind(other), None, "{other}");
    }
}

// ---------------------------------------------------------------------------
// setSftpTimestamps
// ---------------------------------------------------------------------------

// 'calls sftp.setstat with seconds-precision atime/mtime derived from millisecond input'
#[tokio::test]
async fn set_timestamps_sends_whole_seconds() {
    let nas = FakeNas::new();
    nas.file("/r/photo.jpg", "x");
    set_sftp_timestamps(&*nas, "/r/photo.jpg", 1_715_000_000_500, 1_714_000_000_750).await.unwrap();
    assert_eq!(nas.calls_of("set_times"), ["set_times /r/photo.jpg 1715000000 1714000000"]);
}

// 'rejects when sftp.setstat callback fires with an error'
#[tokio::test]
async fn set_timestamps_fails_with_the_server_error() {
    let nas = FakeNas::new();
    nas.file("/r/x", "x").fail(Op::SetTimes, "/r/x", session_error(SessionErrorKind::PermissionDenied, "permission denied"));
    let error = set_sftp_timestamps(&*nas, "/r/x", 1000, 2000).await.unwrap_err();
    assert!(error.to_string().contains("permission denied"));
}
