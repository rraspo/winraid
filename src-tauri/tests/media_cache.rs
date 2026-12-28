//! Acceptance tests for the thumbnail, full-size and video-still caches,
//! mirroring `electron/thumb-cache-freshness.test.js` and
//! `electron/video-frame-cache.test.js`, plus the layout rules that keep a
//! cache the Electron build wrote valid, the thumbnail generator, and the
//! unhappy paths (an unwritable folder, a corrupt facts file).

mod media_support;

use std::fs;
use std::path::PathBuf;

use media_support::*;
use serde_json::{json, Value};
use winraid_lib::media::frame_cache::{
    decode_ipc_bytes, frame_reply, load_video_frame, remove_video_frame, save_video_frame, video_frame_paths,
    LoadedFrame, MAX_FRAME_BYTES,
};
use winraid_lib::media::freshness::{
    cache_state_of, decide_cache_action, parse_requested_modified, stamp_cache_mtime, CacheAction, CacheState,
};
use winraid_lib::media::thumbs::{
    clear_thumb_cache, full_cache_path, invalidate_file, make_thumbnail, read_fresh, thumb_cache_path, thumb_cache_size,
    write_stamped, THUMB_JPEG_QUALITY, THUMB_WIDTH,
};

const REMOTE_MS: f64 = 1_700_000_000_000.0;

fn state(cache_exists: bool, cached_mtime: Option<f64>, requested_modified: Option<f64>) -> CacheState {
    CacheState { cache_exists, cached_mtime, requested_modified }
}

// ---------------------------------------------------------------------------
// decide_cache_action (thumb-cache-freshness.test.js)
// ---------------------------------------------------------------------------

#[test]
fn a_cache_stamped_with_the_requested_modified_time_is_served() {
    assert_eq!(decide_cache_action(state(true, Some(REMOTE_MS), Some(REMOTE_MS))), CacheAction::Serve);
}

#[test]
fn a_cache_older_than_the_requested_time_is_regenerated() {
    assert_eq!(decide_cache_action(state(true, Some(REMOTE_MS - 1000.0), Some(REMOTE_MS))), CacheAction::Regenerate);
}

#[test]
fn a_cache_newer_than_the_requested_time_is_regenerated_too() {
    // A restore or clock skew can leave the cache newer; assume the worst.
    assert_eq!(decide_cache_action(state(true, Some(REMOTE_MS + 1000.0), Some(REMOTE_MS))), CacheAction::Regenerate);
}

#[test]
fn a_missing_cache_is_regenerated() {
    assert_eq!(decide_cache_action(state(false, None, Some(REMOTE_MS))), CacheAction::Regenerate);
}

#[test]
fn a_cache_whose_mtime_cannot_be_read_is_regenerated() {
    assert_eq!(decide_cache_action(state(true, None, Some(REMOTE_MS))), CacheAction::Regenerate);
}

#[test]
fn a_request_without_a_modified_time_never_hits() {
    assert_eq!(decide_cache_action(state(true, Some(REMOTE_MS), None)), CacheAction::Regenerate);
}

#[test]
fn a_one_millisecond_difference_is_a_difference() {
    assert_eq!(decide_cache_action(state(true, Some(REMOTE_MS), Some(REMOTE_MS + 1.0))), CacheAction::Regenerate);
}

// ---------------------------------------------------------------------------
// stamp / read back
// ---------------------------------------------------------------------------

#[test]
fn a_stamped_file_reads_back_as_a_hit_for_the_same_remote_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.jpg");
    fs::write(&path, b"fake jpeg bytes").unwrap();
    stamp_cache_mtime(&path, REMOTE_MS).unwrap();

    let read_back = cache_state_of(&path, Some(REMOTE_MS));
    assert_eq!(read_back, state(true, Some(REMOTE_MS), Some(REMOTE_MS)));
    assert_eq!(decide_cache_action(read_back), CacheAction::Serve);
}

#[test]
fn a_stamp_keeps_the_milliseconds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.jpg");
    fs::write(&path, b"x").unwrap();
    let remote = 1_700_000_000_123.0;
    stamp_cache_mtime(&path, remote).unwrap();
    assert_eq!(cache_state_of(&path, Some(remote)).cached_mtime, Some(remote));
    assert_eq!(decide_cache_action(cache_state_of(&path, Some(remote))), CacheAction::Serve);
}

#[test]
fn stamping_a_missing_file_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    assert!(stamp_cache_mtime(&dir.path().join("absent.jpg"), REMOTE_MS).is_err());
}

#[test]
fn a_file_that_is_not_there_reads_as_no_cache() {
    let dir = tempfile::tempdir().unwrap();
    let missing = cache_state_of(&dir.path().join("absent.jpg"), Some(REMOTE_MS));
    assert_eq!(missing, state(false, None, Some(REMOTE_MS)));
}

#[test]
fn an_unstamped_fresh_write_is_not_a_hit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.jpg");
    fs::write(&path, b"x").unwrap();
    assert_eq!(decide_cache_action(cache_state_of(&path, Some(REMOTE_MS))), CacheAction::Regenerate);
}

#[test]
fn the_modified_time_comes_out_of_the_v_parameter() {
    assert_eq!(parse_requested_modified(Some("v=1700000000000")), Some(1_700_000_000_000.0));
    assert_eq!(parse_requested_modified(Some("thumb=1&v=1700000000000&bust=1")), Some(1_700_000_000_000.0));
    assert_eq!(parse_requested_modified(Some("v=1e12")), Some(1e12));
    assert_eq!(parse_requested_modified(Some("v=1700000000000.5")), Some(1_700_000_000_000.5));
}

#[test]
fn an_empty_or_unreadable_v_is_not_zero() {
    for query in [None, Some(""), Some("v="), Some("v=abc"), Some("v=NaN"), Some("v=Infinity"), Some("v=-Infinity"), Some("thumb=1")] {
        assert_eq!(parse_requested_modified(query), None, "{query:?}");
    }
}

#[test]
fn the_first_v_wins() {
    assert_eq!(parse_requested_modified(Some("v=5&v=9")), Some(5.0));
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

#[test]
fn the_thumbnail_lives_beside_the_connection_named_by_the_path_hash() {
    let base = PathBuf::from("thumbs-base");
    let path = thumb_cache_path(&base, "conn1", "/media/clip.jpg");
    assert_eq!(path, base.join("conn1").join(format!("{}.jpg", sha256_hex("/media/clip.jpg"))));
}

#[test]
fn the_hash_is_of_the_remote_path_bytes_not_its_encoded_form() {
    let base = PathBuf::from("b");
    let path = thumb_cache_path(&base, "c", "/m/ni\u{f1}o.jpg");
    assert_eq!(path.file_name().unwrap().to_str().unwrap(), format!("{}.jpg", sha256_hex("/m/ni\u{f1}o.jpg")));
}

#[test]
fn different_paths_and_connections_never_share_a_file() {
    let base = PathBuf::from("b");
    assert_ne!(thumb_cache_path(&base, "c1", "/a.jpg"), thumb_cache_path(&base, "c1", "/b.jpg"));
    assert_ne!(thumb_cache_path(&base, "c1", "/a.jpg"), thumb_cache_path(&base, "c2", "/a.jpg"));
}

#[test]
fn the_full_size_copy_keeps_the_extension_in_the_full_folder() {
    let base = PathBuf::from("b");
    let path = full_cache_path(&base, "conn1", "/media/Photo.JPG");
    assert_eq!(path, base.join("conn1").join("full").join(format!("{}.JPG", sha256_hex("/media/Photo.JPG"))));
}

#[test]
fn the_extension_follows_node_path_extname() {
    let base = PathBuf::from("b");
    let extension_of = |remote: &str| {
        let name = full_cache_path(&base, "c", remote).file_name().unwrap().to_str().unwrap().to_string();
        name[64..].to_string()
    };
    assert_eq!(extension_of("/a/x.tar.gz"), ".gz");
    assert_eq!(extension_of("/a/x"), "");
    assert_eq!(extension_of("/a/.bashrc"), "");
    assert_eq!(extension_of("/a.d/x"), "");
    assert_eq!(extension_of("/a/x."), ".");
    assert_eq!(extension_of("/a/x.mp4"), ".mp4");
}

#[test]
fn the_video_still_and_its_facts_share_a_hash_in_the_video_folder() {
    let base = PathBuf::from("b");
    let paths = video_frame_paths(&base, "c1", "/media/clip.mp4");
    let hash = sha256_hex("/media/clip.mp4");
    assert_eq!(paths.dir, base.join("c1").join("video"));
    assert_eq!(paths.image, base.join("c1").join("video").join(format!("{hash}.webp")));
    assert_eq!(paths.meta, base.join("c1").join("video").join(format!("{hash}.json")));
}

// ---------------------------------------------------------------------------
// Cache files on disk
// ---------------------------------------------------------------------------

#[test]
fn a_stamped_write_is_read_back_only_for_the_same_remote_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conn1").join("full").join("x.mp4");
    write_stamped(&path, b"payload", Some(REMOTE_MS)).unwrap();

    assert_eq!(read_fresh(&path, Some(REMOTE_MS)).as_deref(), Some(&b"payload"[..]));
    assert_eq!(read_fresh(&path, Some(REMOTE_MS + 1.0)), None);
    assert_eq!(read_fresh(&path, None), None);
}

#[test]
fn a_write_without_a_remote_time_is_kept_but_never_served() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.jpg");
    write_stamped(&path, b"payload", None).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"payload");
    assert_eq!(read_fresh(&path, Some(REMOTE_MS)), None);
}

#[test]
fn reading_a_file_that_is_not_there_is_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_fresh(&dir.path().join("none.jpg"), Some(REMOTE_MS)), None);
}

#[test]
fn rewriting_a_cache_file_replaces_both_bytes_and_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.jpg");
    write_stamped(&path, b"old", Some(REMOTE_MS)).unwrap();
    write_stamped(&path, b"new bytes", Some(REMOTE_MS + 5000.0)).unwrap();
    assert_eq!(read_fresh(&path, Some(REMOTE_MS)), None);
    assert_eq!(read_fresh(&path, Some(REMOTE_MS + 5000.0)).as_deref(), Some(&b"new bytes"[..]));
}

#[test]
fn a_cache_folder_that_cannot_be_created_is_an_error_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file where the folder should go.
    let blocker = dir.path().join("thumbs");
    fs::write(&blocker, b"not a folder").unwrap();
    let path = blocker.join("conn1").join("x.jpg");

    assert!(write_stamped(&path, b"payload", Some(REMOTE_MS)).is_err());
    assert_eq!(fs::read(&blocker).unwrap(), b"not a folder");
}

#[test]
fn the_cache_size_adds_every_file_under_it() {
    let dir = tempfile::tempdir().unwrap();
    write_stamped(&dir.path().join("c1").join("a.jpg"), &[0u8; 100], None).unwrap();
    write_stamped(&dir.path().join("c1").join("full").join("b.mp4"), &[0u8; 250], None).unwrap();
    write_stamped(&dir.path().join("c2").join("video").join("c.webp"), &[0u8; 5], None).unwrap();
    assert_eq!(thumb_cache_size(dir.path()), 355);
}

#[test]
fn the_size_of_a_cache_that_is_not_there_is_zero() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(thumb_cache_size(&dir.path().join("never-created")), 0);
}

#[test]
fn clearing_the_cache_removes_everything_and_is_fine_twice() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("thumbs");
    write_stamped(&base.join("c1").join("a.jpg"), b"x", None).unwrap();
    clear_thumb_cache(&base).unwrap();
    assert!(!base.exists());
    clear_thumb_cache(&base).unwrap();
}

#[test]
fn invalidating_a_file_forgets_its_three_caches_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let target = "/media/clip.mp4";
    let sibling = "/media/other.mp4";

    for remote in [target, sibling] {
        write_stamped(&thumb_cache_path(base, "c1", remote), b"jpg", Some(REMOTE_MS)).unwrap();
        write_stamped(&full_cache_path(base, "c1", remote), b"full", Some(REMOTE_MS)).unwrap();
        save_video_frame(base, "c1", remote, Some(REMOTE_MS), &webp_stub(16), &json!({"duration": 3.0})).unwrap();
    }

    invalidate_file(base, "c1", target);

    assert!(!thumb_cache_path(base, "c1", target).exists());
    assert!(!full_cache_path(base, "c1", target).exists());
    assert_eq!(load_video_frame(base, "c1", target, Some(REMOTE_MS)), LoadedFrame::Miss);
    assert!(thumb_cache_path(base, "c1", sibling).exists());
    assert!(full_cache_path(base, "c1", sibling).exists());
    assert!(matches!(load_video_frame(base, "c1", sibling, Some(REMOTE_MS)), LoadedFrame::Hit { .. }));
}

#[test]
fn invalidating_a_file_that_was_never_cached_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    invalidate_file(dir.path(), "c1", "/never/cached.mp4");
}

// ---------------------------------------------------------------------------
// Thumbnails
// ---------------------------------------------------------------------------

#[test]
fn a_thumbnail_is_240_pixels_wide_whatever_the_source() {
    assert_eq!(THUMB_WIDTH, 240);
    assert_eq!(THUMB_JPEG_QUALITY, 80);
    assert_eq!(jpeg_dimensions(&make_thumbnail(&png(600, 400)).unwrap()), (240, 160));
}

#[test]
fn a_portrait_source_keeps_its_aspect_ratio() {
    assert_eq!(jpeg_dimensions(&make_thumbnail(&png(300, 900)).unwrap()), (240, 720));
}

#[test]
fn a_small_source_is_scaled_up_to_the_width_as_electron_did() {
    assert_eq!(jpeg_dimensions(&make_thumbnail(&png(100, 50)).unwrap()), (240, 120));
}

#[test]
fn a_very_wide_source_keeps_at_least_one_row() {
    let (width, height) = jpeg_dimensions(&make_thumbnail(&png(2400, 3)).unwrap());
    assert_eq!((width, height), (240, 1));
}

#[test]
fn every_raster_format_the_viewer_lists_can_be_thumbnailed() {
    use image::ImageFormat::{Bmp, Gif, Jpeg, Png, WebP};
    for format in [Png, Jpeg, Gif, Bmp, WebP] {
        let bytes = image_bytes(480, 320, format);
        let thumbnail = make_thumbnail(&bytes).unwrap_or_else(|| panic!("{format:?} not thumbnailed"));
        assert_eq!(jpeg_dimensions(&thumbnail), (240, 160), "{format:?}");
    }
}

#[test]
fn bytes_that_are_not_a_raster_image_have_no_thumbnail() {
    assert_eq!(make_thumbnail(b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'/>"), None);
    assert_eq!(make_thumbnail(b"just text"), None);
    assert_eq!(make_thumbnail(&[]), None);
}

#[test]
fn a_truncated_image_has_no_thumbnail_rather_than_a_panic() {
    let whole = png(600, 400);
    assert_eq!(make_thumbnail(&whole[..whole.len() / 3]), None);
}

// ---------------------------------------------------------------------------
// The video still cache (video-frame-cache.test.js)
// ---------------------------------------------------------------------------

const MODIFIED: f64 = 1_760_000_000_000.0;

fn facts() -> Value {
    json!({ "duration": 125.5, "width": 1920, "height": 1080 })
}

#[test]
fn a_saved_frame_and_its_facts_come_back_for_the_same_remote_time() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();

    match load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)) {
        LoadedFrame::Hit { bytes, meta } => {
            assert_eq!(bytes, webp_stub(16));
            assert_eq!(Value::Object(meta), facts());
        }
        LoadedFrame::Miss => panic!("expected a hit"),
    }
}

#[test]
fn a_frame_is_a_miss_once_the_remote_file_changed() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    assert_eq!(load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED + 1000.0)), LoadedFrame::Miss);
}

#[test]
fn nothing_saved_or_no_stated_time_is_a_miss() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)), LoadedFrame::Miss);
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    assert_eq!(load_video_frame(dir.path(), "c1", "/media/clip.mp4", None), LoadedFrame::Miss);
}

#[test]
fn frames_of_different_paths_and_connections_stay_apart() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    assert_eq!(load_video_frame(dir.path(), "c2", "/media/clip.mp4", Some(MODIFIED)), LoadedFrame::Miss);
    assert_eq!(load_video_frame(dir.path(), "c1", "/media/other.mp4", Some(MODIFIED)), LoadedFrame::Miss);
}

#[test]
fn bytes_that_are_not_webp_are_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let png_header = [0x89, 0x50, 0x4e, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let error = save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &png_header, &facts()).unwrap_err();
    assert_eq!(error, "Not a WebP image");
    assert!(!video_frame_paths(dir.path(), "c1", "/media/clip.mp4").image.exists());
    assert!(!video_frame_paths(dir.path(), "c1", "/media/clip.mp4").dir.exists());
}

#[test]
fn a_webp_header_with_nothing_after_it_is_not_an_image() {
    let dir = tempfile::tempdir().unwrap();
    let header_only = webp_stub(0);
    assert_eq!(header_only.len(), 12);
    let error = save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &header_only, &facts()).unwrap_err();
    assert_eq!(error, "Not a WebP image");
}

#[test]
fn an_oversized_frame_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(MAX_FRAME_BYTES, 1024 * 1024);
    let huge = webp_stub(2 * 1024 * 1024);
    let error = save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &huge, &facts()).unwrap_err();
    assert_eq!(error, "Frame too large");
}

#[test]
fn a_frame_of_exactly_the_cap_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let exact = webp_stub(MAX_FRAME_BYTES - 12);
    assert_eq!(exact.len(), MAX_FRAME_BYTES);
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &exact, &facts()).unwrap();
}

#[test]
fn a_save_without_a_usable_remote_time_is_refused_since_it_could_never_be_served() {
    let dir = tempfile::tempdir().unwrap();
    let error = save_video_frame(dir.path(), "c1", "/media/clip.mp4", None, &webp_stub(16), &facts()).unwrap_err();
    assert_eq!(error, "Missing modified time");
    assert!(!video_frame_paths(dir.path(), "c1", "/media/clip.mp4").image.exists());
}

#[test]
fn only_finite_numeric_facts_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    // Infinity cannot cross JSON: it arrives as null.
    let meta = json!({ "duration": null, "width": 640, "height": "480", "extra": "x" });
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &meta).unwrap();
    match load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)) {
        LoadedFrame::Hit { meta, .. } => assert_eq!(Value::Object(meta), json!({ "width": 640 })),
        LoadedFrame::Miss => panic!("expected a hit"),
    }
}

#[test]
fn facts_that_are_not_an_object_are_stored_as_none() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &Value::Null).unwrap();
    match load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)) {
        LoadedFrame::Hit { meta, .. } => assert!(meta.is_empty()),
        LoadedFrame::Miss => panic!("expected a hit"),
    }
}

#[test]
fn a_corrupt_facts_file_still_shows_the_frame() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    fs::write(video_frame_paths(dir.path(), "c1", "/media/clip.mp4").meta, "{not json").unwrap();
    match load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)) {
        LoadedFrame::Hit { bytes, meta } => {
            assert_eq!(bytes, webp_stub(16));
            assert!(meta.is_empty());
        }
        LoadedFrame::Miss => panic!("expected a hit"),
    }
}

#[test]
fn a_missing_facts_file_still_shows_the_frame() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    fs::remove_file(video_frame_paths(dir.path(), "c1", "/media/clip.mp4").meta).unwrap();
    assert!(matches!(load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)), LoadedFrame::Hit { .. }));
}

#[test]
fn removing_a_frame_forgets_the_still_and_its_facts() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    remove_video_frame(dir.path(), "c1", "/media/clip.mp4");
    assert_eq!(load_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED)), LoadedFrame::Miss);
    assert!(!video_frame_paths(dir.path(), "c1", "/media/clip.mp4").meta.exists());
}

#[test]
fn removing_a_frame_that_is_not_there_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    remove_video_frame(dir.path(), "c1", "/media/never.mp4");
}

#[test]
fn a_still_is_stored_as_a_webp_under_the_connection_folder() {
    let dir = tempfile::tempdir().unwrap();
    save_video_frame(dir.path(), "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap();
    let image = video_frame_paths(dir.path(), "c1", "/media/clip.mp4").image;
    assert!(image.starts_with(dir.path().join("c1").join("video")));
    assert_eq!(&fs::read(&image).unwrap()[8..12], b"WEBP");
    assert_eq!(mtime_ms(&image), MODIFIED);
}

#[test]
fn a_cache_folder_that_cannot_be_written_fails_the_save_with_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("thumbs");
    fs::write(&blocker, b"file").unwrap();
    let error = save_video_frame(&blocker, "c1", "/media/clip.mp4", Some(MODIFIED), &webp_stub(16), &facts()).unwrap_err();
    assert!(!error.is_empty());
}

// ---------------------------------------------------------------------------
// Bytes over IPC
// ---------------------------------------------------------------------------

#[test]
fn bytes_arrive_as_an_array_of_numbers() {
    assert_eq!(decode_ipc_bytes(&json!([82, 73, 70, 70, 0, 255])), Some(vec![82, 73, 70, 70, 0, 255]));
    assert_eq!(decode_ipc_bytes(&json!([])), Some(vec![]));
}

#[test]
fn bytes_also_arrive_as_the_object_json_makes_of_a_typed_array() {
    assert_eq!(decode_ipc_bytes(&json!({ "0": 82, "1": 73, "2": 70 })), Some(vec![82, 73, 70]));
}

#[test]
fn an_object_keyed_out_of_order_is_read_by_index() {
    assert_eq!(decode_ipc_bytes(&json!({ "2": 3, "0": 1, "1": 2 })), Some(vec![1, 2, 3]));
}

#[test]
fn bytes_that_are_not_bytes_are_refused() {
    for value in [
        json!("RIFF"),
        json!(42),
        json!(null),
        json!([1, 256]),
        json!([1, -1]),
        json!([1.5]),
        json!(["a"]),
        json!({ "0": 1, "2": 3 }),
        json!({ "a": 1 }),
    ] {
        assert_eq!(decode_ipc_bytes(&value), None, "{value}");
    }
}

#[test]
fn a_hit_reply_carries_the_bytes_as_numbers_and_the_facts() {
    let loaded = LoadedFrame::Hit { bytes: vec![1, 2, 3], meta: serde_json::Map::from_iter([("width".to_string(), json!(640))]) };
    assert_eq!(frame_reply(&loaded), json!({ "hit": true, "bytes": [1, 2, 3], "meta": { "width": 640 } }));
}

#[test]
fn a_miss_reply_is_just_the_miss() {
    assert_eq!(frame_reply(&LoadedFrame::Miss), json!({ "hit": false }));
}
