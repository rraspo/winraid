//! Acceptance tests for the `nas-stream` protocol service: what a request
//! becomes (status, headers, body), served from an in-memory source and a
//! real temp-folder cache. The Electron handler this replaces was only
//! exercised through the app; every rule in `MediaService::handle`'s docs is
//! pinned here, including the ones Electron got wrong (a suffix range read as
//! `0-n`, a bad percent escape answered 500, a video asked for with
//! `thumb=1` buffered whole).

mod media_support;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use media_support::*;
use winraid_lib::media::freshness::cache_state_of;
use winraid_lib::media::range::{MAX_FULL_BODY_BYTES, MAX_WINDOW_BYTES};
use winraid_lib::media::response::MediaResponse;
use winraid_lib::media::stream::{MediaRequest, MediaService, CACHE_CONTROL, THUMBNAIL_CONCURRENCY};
use winraid_lib::media::thumbs::{full_cache_path, thumb_cache_path};
use winraid_lib::remote::{SessionError, SessionErrorKind};

const MODIFIED: f64 = 1_700_000_000_000.0;

struct Rig {
    service: MediaService<FakeProvider>,
    source: Arc<FakeSource>,
    provider: Arc<FakeProvider>,
    cache: tempfile::TempDir,
}

fn rig() -> Rig {
    let source = FakeSource::new();
    let provider = FakeProvider::with(source.clone());
    let cache = tempfile::tempdir().unwrap();
    let service = MediaService::new(provider.clone(), cache.path().to_path_buf());
    Rig { service, source, provider, cache }
}

fn assert_cors(response: &MediaResponse) {
    assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"), "status {}", response.status);
    assert!(response.header("Access-Control-Expose-Headers").is_some_and(|value| value.contains("Content-Range")));
}

fn body_text(response: &MediaResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

fn lost() -> SessionError {
    SessionError::new(SessionErrorKind::ChannelLost, "Connection lost")
}

// ---------------------------------------------------------------------------
// Methods and bad requests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_preflight_is_answered_without_asking_for_the_connection() {
    let rig = rig();
    let request = MediaRequest { method: "OPTIONS".into(), ..get("/media/clip.mp4") };
    let response = rig.service.handle(request).await;

    assert_eq!(response.status, 204);
    assert_cors(&response);
    assert!(response.header("Access-Control-Allow-Headers").unwrap().contains("Range"));
    assert!(rig.provider.asked().is_empty());
}

#[tokio::test]
async fn the_method_is_matched_in_any_case() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(100));
    let response = rig.service.handle(MediaRequest { method: "get".into(), ..get_range("/media/clip.mp4", "bytes=0-9") }).await;
    assert_eq!(response.status, 206);
}

#[tokio::test]
async fn a_method_the_protocol_does_not_serve_is_a_405_that_lists_the_ones_it_does() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(100));
    for method in ["POST", "PUT", "DELETE", "PATCH"] {
        let response = rig.service.handle(MediaRequest { method: method.into(), ..get("/media/clip.mp4") }).await;
        assert_eq!(response.status, 405, "{method}");
        assert_eq!(response.header("Allow"), Some("GET, HEAD, OPTIONS"));
        assert_cors(&response);
    }
    assert!(rig.provider.asked().is_empty());
}

#[tokio::test]
async fn an_invalid_path_is_a_400_and_never_reaches_the_nas() {
    let rig = rig();
    for uri_path in ["/", "/conn1", "/conn1/a/../b", "//media/clip.mp4"] {
        let response = rig.service.handle(MediaRequest { uri_path: uri_path.into(), ..get("/x") }).await;
        assert_eq!(response.status, 400, "{uri_path}");
        assert_eq!(body_text(&response), "Bad Request");
        assert_cors(&response);
    }
    assert!(rig.provider.asked().is_empty());
}

#[tokio::test]
async fn a_broken_percent_escape_is_a_400_not_a_500() {
    let rig = rig();
    let response = rig.service.handle(MediaRequest { uri_path: "/conn1/media/100%.mp4".into(), ..get("/x") }).await;
    assert_eq!(response.status, 400);
    assert_cors(&response);
}

#[tokio::test]
async fn an_unknown_connection_is_a_404_that_says_so() {
    let rig = rig();
    let request = MediaRequest { uri_path: "/other/media/clip.mp4".into(), ..get("/x") };
    let response = rig.service.handle(request).await;
    assert_eq!(response.status, 404);
    assert_eq!(body_text(&response), "Connection not found or unavailable");
    assert_cors(&response);
    assert_eq!(rig.provider.asked(), ["other"]);
}

#[tokio::test]
async fn a_missing_file_is_a_404_with_and_without_a_range() {
    let rig = rig();
    for request in [get("/media/gone.mp4"), get_range("/media/gone.mp4", "bytes=0-9")] {
        let response = rig.service.handle(request).await;
        assert_eq!(response.status, 404);
        assert_eq!(body_text(&response), "File not found");
        assert_cors(&response);
    }
}

#[tokio::test]
async fn a_stat_that_fails_for_any_reason_is_a_404() {
    let rig = rig();
    rig.source.file("/media/locked.mp4", pattern(10)).fail_stat(
        "/media/locked.mp4",
        SessionError::new(SessionErrorKind::PermissionDenied, "Permission denied"),
    );
    assert_eq!(rig.service.handle(get("/media/locked.mp4")).await.status, 404);
}

// ---------------------------------------------------------------------------
// Ranges
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_closed_range_is_a_206_with_exactly_those_bytes() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=0-99")).await;

    assert_eq!(response.status, 206);
    assert_eq!(response.body, pattern(10_000)[..100].to_vec());
    assert_eq!(response.header("Content-Type"), Some("video/mp4"));
    assert_eq!(response.header("Content-Length"), Some("100"));
    assert_eq!(response.header("Content-Range"), Some("bytes 0-99/10000"));
    assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
    assert_eq!(response.header("Cache-Control"), Some(CACHE_CONTROL));
    assert_cors(&response);
}

#[tokio::test]
async fn the_cache_control_is_private_and_five_minutes() {
    assert_eq!(CACHE_CONTROL, "private, max-age=300");
}

#[tokio::test]
async fn an_open_ended_range_runs_to_the_end_of_the_file() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=9000-")).await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 9000-9999/10000"));
    assert_eq!(response.body, pattern(10_000)[9000..].to_vec());
}

#[tokio::test]
async fn a_suffix_range_is_the_end_of_the_file() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=-500")).await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 9500-9999/10000"));
    assert_eq!(response.body, pattern(10_000)[9500..].to_vec());
}

#[tokio::test]
async fn a_range_past_the_end_is_shortened() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=9990-99999")).await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 9990-9999/10000"));
    assert_eq!(response.header("Content-Length"), Some("10"));
}

#[tokio::test]
async fn a_range_that_misses_the_file_is_a_416_naming_its_size() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    for header in ["bytes=10000-", "bytes=20000-30000", "bytes=-0"] {
        let response = rig.service.handle(get_range("/media/clip.mp4", header)).await;
        assert_eq!(response.status, 416, "{header}");
        assert_eq!(response.header("Content-Range"), Some("bytes */10000"), "{header}");
        assert!(response.body.is_empty());
        assert_cors(&response);
    }
    assert!(rig.source.read_calls().is_empty(), "a 416 reads nothing");
}

#[tokio::test]
async fn any_range_of_an_empty_file_is_a_416() {
    let rig = rig();
    rig.source.file("/media/empty.mp4", []);
    let response = rig.service.handle(get_range("/media/empty.mp4", "bytes=0-")).await;
    assert_eq!(response.status, 416);
    assert_eq!(response.header("Content-Range"), Some("bytes */0"));
}

#[tokio::test]
async fn an_unreadable_range_header_gets_the_whole_file() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(1000));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=0-1,5-6")).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, pattern(1000));
    assert_eq!(response.header("Content-Range"), None);
}

#[tokio::test]
async fn a_reply_is_capped_at_the_window_and_only_that_much_is_read() {
    let rig = rig();
    let size = 6 * 1024 * 1024;
    rig.source.big_file("/media/big.mp4", size);
    let response = rig.service.handle(get_range("/media/big.mp4", "bytes=0-")).await;

    assert_eq!(response.status, 206);
    assert_eq!(response.body.len() as u64, MAX_WINDOW_BYTES);
    assert_eq!(response.header("Content-Range"), Some(format!("bytes 0-{}/{size}", MAX_WINDOW_BYTES - 1).as_str()));
    assert_eq!(response.header("Content-Length"), Some(MAX_WINDOW_BYTES.to_string().as_str()));
    assert_eq!(rig.source.read_calls(), vec![("/media/big.mp4".to_string(), 0, MAX_WINDOW_BYTES)]);
    assert_eq!(response.body[MAX_WINDOW_BYTES as usize - 1], pattern_byte_at(MAX_WINDOW_BYTES as usize - 1));
}

#[tokio::test]
async fn following_the_window_reads_the_rest_with_no_gap_and_no_overlap() {
    let rig = rig();
    let size = 6 * 1024 * 1024u64;
    rig.source.big_file("/media/big.mp4", size);
    let first = rig.service.handle(get_range("/media/big.mp4", "bytes=0-")).await;
    let next_start = MAX_WINDOW_BYTES;
    let second = rig.service.handle(get_range("/media/big.mp4", &format!("bytes={next_start}-"))).await;

    assert_eq!(second.status, 206);
    assert_eq!(second.header("Content-Range"), Some(format!("bytes {next_start}-{}/{size}", size - 1).as_str()));
    assert_eq!((first.body.len() + second.body.len()) as u64, size);
    assert_eq!(second.body[0], pattern_byte_at(next_start as usize));
}

#[tokio::test]
async fn the_content_type_follows_the_extension() {
    let rig = rig();
    rig.source.file("/m/a.mkv", pattern(10)).file("/m/b.bin", pattern(10)).file("/m/c.opus", pattern(10));
    let kinds = [("/m/a.mkv", "video/x-matroska"), ("/m/b.bin", "application/octet-stream"), ("/m/c.opus", "audio/ogg; codecs=opus")];
    for (path, expected) in kinds {
        let response = rig.service.handle(get_range(path, "bytes=0-4")).await;
        assert_eq!(response.header("Content-Type"), Some(expected), "{path}");
    }
}

#[tokio::test]
async fn a_range_of_a_thumbnail_request_is_still_a_range() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    let request = MediaRequest { range: Some("bytes=0-7".into()), ..get_with_query("/media/pic.png", "thumb=1&v=1") };
    let response = rig.service.handle(request).await;
    assert_eq!(response.status, 206);
    assert_eq!(&response.body[..4], &[0x89, b'P', b'N', b'G']);
}

#[tokio::test]
async fn a_range_is_never_cached() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    rig.service.handle(MediaRequest { range: Some("bytes=0-7".into()), ..get_with_query("/media/pic.png", "v=5") }).await;
    assert!(!full_cache_path(rig.cache.path(), "conn1", "/media/pic.png").exists());
    assert!(!thumb_cache_path(rig.cache.path(), "conn1", "/media/pic.png").exists());
}

#[tokio::test]
async fn a_head_request_carries_the_headers_of_the_get_and_no_body() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000));
    let response = rig.service.handle(MediaRequest { method: "HEAD".into(), ..get_range("/media/clip.mp4", "bytes=0-99") }).await;
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Length"), Some("100"));
    assert_eq!(response.header("Content-Range"), Some("bytes 0-99/10000"));
    assert!(response.body.is_empty());
}

#[tokio::test]
async fn a_head_for_the_whole_file_states_its_length() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(1234));
    let response = rig.service.handle(MediaRequest { method: "HEAD".into(), ..get("/media/clip.mp4") }).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Length"), Some("1234"));
    assert!(response.body.is_empty());
}

#[tokio::test]
async fn the_pool_is_touched_whenever_a_connection_is_used() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(100));
    rig.service.handle(get_range("/media/clip.mp4", "bytes=0-9")).await;
    assert_eq!(rig.provider.touched(), ["conn1"]);
}

// ---------------------------------------------------------------------------
// Unhappy paths while reading
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_connection_lost_mid_read_is_a_500_and_leaves_no_cache() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400)).fail_read("/media/pic.png", lost());
    let response = rig.service.handle(get_with_query("/media/pic.png", "v=5")).await;

    assert_eq!(response.status, 500);
    assert_eq!(body_text(&response), "Internal Server Error");
    assert_cors(&response);
    assert!(!full_cache_path(rig.cache.path(), "conn1", "/media/pic.png").exists());
    assert!(!thumb_cache_path(rig.cache.path(), "conn1", "/media/pic.png").exists());
}

#[tokio::test]
async fn a_connection_lost_during_a_ranged_read_is_a_500() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(10_000)).fail_read("/media/clip.mp4", lost());
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=0-99")).await;
    assert_eq!(response.status, 500);
    assert_cors(&response);
}

#[tokio::test]
async fn a_file_that_vanishes_between_stat_and_read_is_a_404() {
    let rig = rig();
    rig.source
        .file("/media/clip.mp4", pattern(10_000))
        .fail_read("/media/clip.mp4", SessionError::new(SessionErrorKind::NoSuchFile, "No such file"));
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=0-99")).await;
    assert_eq!(response.status, 404);
    assert_eq!(body_text(&response), "File not found");
}

#[tokio::test]
async fn a_file_that_shrank_is_answered_with_what_was_actually_read() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(6000)).stat_reports("/media/clip.mp4", 10_000);
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=5000-9999")).await;

    assert_eq!(response.status, 206);
    assert_eq!(response.body.len(), 1000);
    assert_eq!(response.header("Content-Length"), Some("1000"));
    assert_eq!(response.header("Content-Range"), Some("bytes 5000-5999/10000"));
}

#[tokio::test]
async fn a_read_of_nothing_where_bytes_were_promised_is_a_500() {
    let rig = rig();
    rig.source.file("/media/clip.mp4", pattern(6000)).stat_reports("/media/clip.mp4", 10_000);
    let response = rig.service.handle(get_range("/media/clip.mp4", "bytes=7000-8000")).await;
    assert_eq!(response.status, 500);
}

// ---------------------------------------------------------------------------
// The whole file and the full-size cache
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_whole_file_is_a_200_with_its_length_and_content_type() {
    let rig = rig();
    let picture = png(300, 200);
    rig.source.file("/media/pic.png", &picture);
    let response = rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;

    assert_eq!(response.status, 200);
    assert_eq!(response.body, picture);
    assert_eq!(response.header("Content-Type"), Some("image/png"));
    assert_eq!(response.header("Content-Length"), Some(picture.len().to_string().as_str()));
    assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
    assert_eq!(response.header("Cache-Control"), Some(CACHE_CONTROL));
    assert_cors(&response);
}

#[tokio::test]
async fn an_empty_file_is_a_200_with_nothing() {
    let rig = rig();
    rig.source.file("/media/empty.txt", []);
    let response = rig.service.handle(get("/media/empty.txt")).await;
    assert_eq!(response.status, 200);
    assert!(response.body.is_empty());
    assert_eq!(response.header("Content-Length"), Some("0"));
}

#[tokio::test]
async fn the_whole_file_is_stored_stamped_and_served_from_disk_next_time() {
    let rig = rig();
    let picture = png(300, 200);
    rig.source.file("/media/pic.png", &picture);
    let query = format!("v={}", MODIFIED as u64);

    let first = rig.service.handle(get_with_query("/media/pic.png", &query)).await;
    let stored = full_cache_path(rig.cache.path(), "conn1", "/media/pic.png");
    assert_eq!(fs::read(&stored).unwrap(), picture);
    assert_eq!(mtime_ms(&stored), MODIFIED);

    let reads_after_first = rig.source.read_calls().len();
    let stats_after_first = rig.source.stat_calls().len();
    let second = rig.service.handle(get_with_query("/media/pic.png", &query)).await;

    assert_eq!(second.status, 200);
    assert_eq!(second.body, first.body);
    assert_eq!(second.header("Content-Length"), first.header("Content-Length"));
    assert_eq!(second.header("Content-Type"), Some("image/png"));
    assert_eq!(second.header("Accept-Ranges"), Some("bytes"));
    assert_cors(&second);
    assert_eq!(rig.source.read_calls().len(), reads_after_first, "a hit reads nothing");
    assert_eq!(rig.source.stat_calls().len(), stats_after_first, "a hit costs no stat");
}

#[tokio::test]
async fn a_cache_hit_is_served_without_the_connection_being_asked_for() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(300, 200));
    rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;
    let asked_before = rig.provider.asked().len();

    let response = rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;
    assert_eq!(response.status, 200);
    assert_eq!(rig.provider.asked().len(), asked_before);
}

#[tokio::test]
async fn a_changed_modified_time_is_read_again_and_replaces_the_cache() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(300, 200));
    rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;
    let reads = rig.source.read_calls().len();

    let newer = png(320, 240);
    rig.source.file("/media/pic.png", &newer);
    let response = rig.service.handle(get_with_query("/media/pic.png", "v=1700000005000")).await;

    assert_eq!(response.body, newer);
    assert!(rig.source.read_calls().len() > reads);
    let stored = full_cache_path(rig.cache.path(), "conn1", "/media/pic.png");
    assert_eq!(fs::read(&stored).unwrap(), newer);
    assert_eq!(mtime_ms(&stored), 1_700_000_005_000.0);
}

#[tokio::test]
async fn a_request_without_a_modified_time_is_never_answered_from_the_cache() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(300, 200));
    rig.service.handle(get("/media/pic.png")).await;
    let reads = rig.source.read_calls().len();
    rig.service.handle(get("/media/pic.png")).await;
    assert!(rig.source.read_calls().len() > reads);
}

#[tokio::test]
async fn bust_discards_the_cached_copy_even_when_it_is_fresh() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(300, 200));
    rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;
    let reads = rig.source.read_calls().len();

    let cropped = png(100, 100);
    rig.source.file("/media/pic.png", &cropped);
    let response = rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000&bust=1")).await;

    assert_eq!(response.body, cropped);
    assert!(rig.source.read_calls().len() > reads);
}

#[tokio::test]
async fn a_whole_image_also_gets_a_thumbnail_so_the_grid_does_not_download_it_again() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    rig.service.handle(get_with_query("/media/pic.png", "v=1700000000000")).await;

    let thumb = thumb_cache_path(rig.cache.path(), "conn1", "/media/pic.png");
    assert_eq!(jpeg_dimensions(&fs::read(&thumb).unwrap()), (240, 160));
    assert_eq!(mtime_ms(&thumb), MODIFIED);
}

#[tokio::test]
async fn a_whole_file_that_is_not_an_image_gets_no_thumbnail() {
    let rig = rig();
    rig.source.file("/media/notes.txt", b"hello");
    rig.service.handle(get_with_query("/media/notes.txt", "v=1")).await;
    assert!(!thumb_cache_path(rig.cache.path(), "conn1", "/media/notes.txt").exists());
    assert!(full_cache_path(rig.cache.path(), "conn1", "/media/notes.txt").exists());
}

#[tokio::test]
async fn a_file_over_the_whole_body_cap_is_answered_in_windows_and_not_cached() {
    let rig = rig();
    let size = MAX_FULL_BODY_BYTES + 1;
    rig.source.big_file("/media/huge.mkv", size);
    let response = rig.service.handle(get_with_query("/media/huge.mkv", "v=1")).await;

    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some(format!("bytes 0-{}/{size}", MAX_WINDOW_BYTES - 1).as_str()));
    assert_eq!(response.body.len() as u64, MAX_WINDOW_BYTES);
    assert!(!full_cache_path(rig.cache.path(), "conn1", "/media/huge.mkv").exists());
}

#[tokio::test]
async fn a_video_asked_for_as_a_thumbnail_is_not_a_thumbnail() {
    let rig = rig();
    let size = MAX_FULL_BODY_BYTES + 1;
    rig.source.big_file("/media/huge.mkv", size);
    let response = rig.service.handle(get_with_query("/media/huge.mkv", "thumb=1&v=1")).await;
    assert_eq!(response.status, 206, "thumb=1 on a video is the file itself, windowed");
    assert!(!thumb_cache_path(rig.cache.path(), "conn1", "/media/huge.mkv").exists());
}

// ---------------------------------------------------------------------------
// Thumbnails
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_thumbnail_miss_downloads_the_image_and_serves_a_240_pixel_jpeg() {
    let rig = rig();
    let picture = png(600, 400);
    rig.source.file("/media/pic.png", &picture);
    let response = rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;

    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Type"), Some("image/jpeg"));
    assert_eq!(response.header("Cache-Control"), Some(CACHE_CONTROL));
    assert_eq!(jpeg_dimensions(&response.body), (240, 160));
    assert_cors(&response);
    // The whole file was read, once over.
    assert_eq!(rig.source.bytes_requested(), picture.len() as u64);
    assert_eq!(rig.source.read_calls().first().map(|(_, start, _)| *start), Some(0));
}

#[tokio::test]
async fn a_thumbnail_miss_stores_both_the_thumbnail_and_the_full_size_copy_stamped() {
    let rig = rig();
    let picture = png(600, 400);
    rig.source.file("/media/pic.png", &picture);
    let response = rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;

    let thumb = thumb_cache_path(rig.cache.path(), "conn1", "/media/pic.png");
    let full = full_cache_path(rig.cache.path(), "conn1", "/media/pic.png");
    assert_eq!(fs::read(&thumb).unwrap(), response.body);
    assert_eq!(fs::read(&full).unwrap(), picture);
    assert_eq!(mtime_ms(&thumb), MODIFIED);
    assert_eq!(mtime_ms(&full), MODIFIED);
}

#[tokio::test]
async fn a_thumbnail_hit_costs_no_stat_no_read_and_no_connection() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    let first = rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;
    let (asked, stats, reads) = (rig.provider.asked().len(), rig.source.stat_calls().len(), rig.source.read_calls().len());

    let second = rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;

    assert_eq!(second.status, 200);
    assert_eq!(second.body, first.body);
    assert_eq!(second.header("Content-Type"), Some("image/jpeg"));
    assert_eq!((rig.provider.asked().len(), rig.source.stat_calls().len(), rig.source.read_calls().len()), (asked, stats, reads));
}

#[tokio::test]
async fn a_thumbnail_is_regenerated_when_the_file_changed() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;
    rig.source.file("/media/pic.png", png(300, 600));
    let response = rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000009000")).await;
    assert_eq!(jpeg_dimensions(&response.body), (240, 480));
}

#[tokio::test]
async fn a_thumbnail_request_without_a_modified_time_is_never_a_hit() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    rig.service.handle(get_with_query("/media/pic.png", "thumb=1")).await;
    let reads = rig.source.read_calls().len();
    rig.service.handle(get_with_query("/media/pic.png", "thumb=1")).await;
    assert!(rig.source.read_calls().len() > reads);
}

#[tokio::test]
async fn an_svg_thumbnail_is_the_svg_itself_and_no_thumbnail_is_stored() {
    let rig = rig();
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'/>".to_vec();
    rig.source.file("/media/vector.svg", &svg);
    let response = rig.service.handle(get_with_query("/media/vector.svg", "thumb=1&v=7")).await;

    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Type"), Some("image/svg+xml"));
    assert_eq!(response.body, svg);
    assert!(!thumb_cache_path(rig.cache.path(), "conn1", "/media/vector.svg").exists());
}

#[tokio::test]
async fn an_image_the_decoder_rejects_is_served_as_it_is() {
    let rig = rig();
    rig.source.file("/media/broken.png", b"this is not a png");
    let response = rig.service.handle(get_with_query("/media/broken.png", "thumb=1&v=7")).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Type"), Some("image/png"));
    assert_eq!(response.body, b"this is not a png");
}

#[tokio::test]
async fn a_cache_folder_that_cannot_be_written_never_fails_a_thumbnail() {
    let source = FakeSource::new();
    source.file("/media/pic.png", png(600, 400));
    let provider = FakeProvider::with(source.clone());
    let sandbox = tempfile::tempdir().unwrap();
    // A regular file where the cache folder should be.
    let blocker = sandbox.path().join("thumbs");
    fs::write(&blocker, b"not a folder").unwrap();
    let service = MediaService::new(provider, blocker.clone());

    let response = service.handle(get_with_query("/media/pic.png", "thumb=1&v=1700000000000")).await;

    assert_eq!(response.status, 200);
    assert_eq!(jpeg_dimensions(&response.body), (240, 160));
    assert_eq!(fs::read(&blocker).unwrap(), b"not a folder");
}

#[tokio::test]
async fn a_cache_folder_that_cannot_be_written_never_fails_a_whole_file_either() {
    let source = FakeSource::new();
    let picture = png(300, 200);
    source.file("/media/pic.png", &picture);
    let provider = FakeProvider::with(source);
    let sandbox = tempfile::tempdir().unwrap();
    let blocker = sandbox.path().join("thumbs");
    fs::write(&blocker, b"not a folder").unwrap();
    let service = MediaService::new(provider, blocker);

    let response = service.handle(get_with_query("/media/pic.png", "v=1")).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, picture);
}

#[tokio::test]
async fn no_more_than_four_thumbnails_are_downloaded_at_once() {
    assert_eq!(THUMBNAIL_CONCURRENCY, 4);
    let rig = rig();
    rig.source.set_read_delay(Duration::from_millis(40));
    let picture = png(64, 48);
    for index in 0..12 {
        rig.source.file(&format!("/media/p{index}.png"), &picture);
    }

    let requests = (0..12).map(|index| rig.service.handle(get_with_query(&format!("/media/p{index}.png"), "thumb=1&v=1")));
    let responses = futures_util::future::join_all(requests).await;

    assert!(responses.iter().all(|response| response.status == 200));
    let peak = rig.source.max_concurrent_reads();
    assert!(peak <= THUMBNAIL_CONCURRENCY, "{peak} downloads at once");
    assert!(peak >= 2, "the cap should still allow some parallelism, saw {peak}");
}

#[tokio::test]
async fn cached_connections_stay_apart() {
    let rig = rig();
    rig.source.file("/media/pic.png", png(600, 400));
    rig.service.handle(get_with_query("/media/pic.png", "thumb=1&v=1")).await;
    assert!(thumb_cache_path(rig.cache.path(), "conn1", "/media/pic.png").exists());
    assert!(!thumb_cache_path(rig.cache.path(), "conn2", "/media/pic.png").exists());
    let state = cache_state_of(&thumb_cache_path(rig.cache.path(), "conn2", "/media/pic.png"), Some(1.0));
    assert!(!state.cache_exists);
}
