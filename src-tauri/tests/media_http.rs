//! Acceptance tests for the pure HTTP pieces of the `nas-stream` protocol:
//! Range parsing and reply planning, content types and CORS (mirroring
//! `electron/nas-stream-cors.test.js`), and the request URL. The Electron
//! `parseRange` answered 416 to a suffix range read as `0-n` and to any
//! range that ran past the end, and read `bytes=-500` as the first 501
//! bytes; the cases below pin the RFC 9110 behaviour instead.

mod media_support;

use winraid_lib::media::cors::{preflight_response, with_cors, EXPOSED_HEADERS};
use winraid_lib::media::mime::mime_for_path;
use winraid_lib::media::range::{
    content_range, parse_range, plan_body, BodyPlan, RangeDecision, MAX_FULL_BODY_BYTES, MAX_WINDOW_BYTES,
};
use winraid_lib::media::response::MediaResponse;
use winraid_lib::media::stream::{parse_stream_url, StreamTarget, UrlError};
use winraid_lib::media::{COMMANDS, EVENTS, PROTOCOL_ORIGIN, PROTOCOL_SCHEME};

use RangeDecision::{Partial, Unsatisfiable, Whole};

// ---------------------------------------------------------------------------
// parse_range
// ---------------------------------------------------------------------------

#[test]
fn no_range_header_means_the_whole_file() {
    assert_eq!(parse_range(None, 1000), Whole);
    assert_eq!(parse_range(Some(""), 1000), Whole);
}

#[test]
fn a_closed_range_is_served_as_asked() {
    assert_eq!(parse_range(Some("bytes=0-99"), 1000), Partial { start: 0, end: 99 });
    assert_eq!(parse_range(Some("bytes=500-500"), 1000), Partial { start: 500, end: 500 });
    assert_eq!(parse_range(Some("bytes=0-999"), 1000), Partial { start: 0, end: 999 });
}

#[test]
fn an_open_ended_range_runs_to_the_last_byte() {
    assert_eq!(parse_range(Some("bytes=0-"), 1000), Partial { start: 0, end: 999 });
    assert_eq!(parse_range(Some("bytes=900-"), 1000), Partial { start: 900, end: 999 });
    assert_eq!(parse_range(Some("bytes=999-"), 1000), Partial { start: 999, end: 999 });
}

#[test]
fn a_suffix_range_is_the_last_n_bytes_not_the_first() {
    assert_eq!(parse_range(Some("bytes=-500"), 1000), Partial { start: 500, end: 999 });
    assert_eq!(parse_range(Some("bytes=-1"), 1000), Partial { start: 999, end: 999 });
}

#[test]
fn a_suffix_longer_than_the_file_is_the_whole_file_as_a_partial_reply() {
    assert_eq!(parse_range(Some("bytes=-5000"), 1000), Partial { start: 0, end: 999 });
}

#[test]
fn a_range_running_past_the_end_is_shortened_not_refused() {
    assert_eq!(parse_range(Some("bytes=900-99999"), 1000), Partial { start: 900, end: 999 });
    assert_eq!(parse_range(Some("bytes=0-1000"), 1000), Partial { start: 0, end: 999 });
}

#[test]
fn a_range_starting_at_or_past_the_end_is_unsatisfiable() {
    assert_eq!(parse_range(Some("bytes=1000-"), 1000), Unsatisfiable);
    assert_eq!(parse_range(Some("bytes=1000-1500"), 1000), Unsatisfiable);
    assert_eq!(parse_range(Some("bytes=99999-"), 1000), Unsatisfiable);
}

#[test]
fn a_zero_length_suffix_is_unsatisfiable() {
    assert_eq!(parse_range(Some("bytes=-0"), 1000), Unsatisfiable);
}

#[test]
fn an_empty_file_has_no_satisfiable_range() {
    for header in ["bytes=0-", "bytes=0-0", "bytes=-1", "bytes=5-9"] {
        assert_eq!(parse_range(Some(header), 0), Unsatisfiable, "{header}");
    }
}

#[test]
fn a_range_the_server_cannot_read_is_ignored_and_the_whole_file_is_served() {
    for header in [
        "bytes=abc",
        "bytes=5-2",
        "bytes=-",
        "bytes=",
        "bytes",
        "items=0-5",
        "bytes=0-1,5-6",
        "bytes=a-b",
        "0-5",
        "bytes=-5-9",
        "bytes=1.5-3",
    ] {
        assert_eq!(parse_range(Some(header), 1000), Whole, "{header}");
    }
}

#[test]
fn the_unit_is_case_insensitive() {
    assert_eq!(parse_range(Some("Bytes=0-9"), 1000), Partial { start: 0, end: 9 });
    assert_eq!(parse_range(Some("BYTES=0-9"), 1000), Partial { start: 0, end: 9 });
}

#[test]
fn numbers_beyond_u64_saturate_instead_of_failing() {
    assert_eq!(parse_range(Some("bytes=0-99999999999999999999999"), 1000), Partial { start: 0, end: 999 });
    assert_eq!(parse_range(Some("bytes=99999999999999999999999-"), 1000), Unsatisfiable);
}

#[test]
fn a_file_as_large_as_u64_allows_does_not_overflow() {
    assert_eq!(
        parse_range(Some("bytes=18446744073709551600-"), u64::MAX),
        Partial { start: 18446744073709551600, end: u64::MAX - 1 }
    );
}

// ---------------------------------------------------------------------------
// plan_body / content_range
// ---------------------------------------------------------------------------

#[test]
fn the_reply_cap_is_what_the_spike_measured() {
    assert_eq!(MAX_WINDOW_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_FULL_BODY_BYTES, 64 * 1024 * 1024);
}

#[test]
fn a_small_file_without_a_range_is_answered_whole() {
    assert_eq!(plan_body(None, 1000), BodyPlan::Full { size: 1000 });
}

#[test]
fn an_empty_file_without_a_range_is_a_200_with_nothing() {
    assert_eq!(plan_body(None, 0), BodyPlan::Full { size: 0 });
}

#[test]
fn a_file_exactly_at_the_whole_body_cap_is_still_whole() {
    assert_eq!(plan_body(None, MAX_FULL_BODY_BYTES), BodyPlan::Full { size: MAX_FULL_BODY_BYTES });
}

#[test]
fn a_file_over_the_cap_without_a_range_is_answered_as_bytes_from_zero() {
    let size = MAX_FULL_BODY_BYTES + 1;
    assert_eq!(plan_body(None, size), BodyPlan::Partial { start: 0, end: MAX_WINDOW_BYTES - 1, size });
}

#[test]
fn a_ranged_reply_is_planned_as_asked_when_it_fits_the_window() {
    assert_eq!(plan_body(Some("bytes=10-19"), 1000), BodyPlan::Partial { start: 10, end: 19, size: 1000 });
    assert_eq!(plan_body(Some("bytes=-100"), 1000), BodyPlan::Partial { start: 900, end: 999, size: 1000 });
}

#[test]
fn a_ranged_reply_longer_than_the_window_is_shortened_to_it() {
    let size = 50 * 1024 * 1024;
    assert_eq!(
        plan_body(Some("bytes=0-"), size),
        BodyPlan::Partial { start: 0, end: MAX_WINDOW_BYTES - 1, size }
    );
    assert_eq!(
        plan_body(Some("bytes=1000-"), size),
        BodyPlan::Partial { start: 1000, end: 1000 + MAX_WINDOW_BYTES - 1, size }
    );
}

#[test]
fn a_window_that_ends_exactly_on_the_cap_is_not_shortened() {
    let size = 10 * MAX_WINDOW_BYTES;
    let header = format!("bytes=0-{}", MAX_WINDOW_BYTES - 1);
    assert_eq!(plan_body(Some(&header), size), BodyPlan::Partial { start: 0, end: MAX_WINDOW_BYTES - 1, size });
}

#[test]
fn a_tail_shorter_than_the_window_ends_at_the_last_byte() {
    let size = MAX_WINDOW_BYTES + 10;
    assert_eq!(
        plan_body(Some(&format!("bytes={}-", MAX_WINDOW_BYTES)), size),
        BodyPlan::Partial { start: MAX_WINDOW_BYTES, end: size - 1, size }
    );
}

#[test]
fn an_unsatisfiable_range_is_planned_with_the_file_size() {
    assert_eq!(plan_body(Some("bytes=5000-"), 1000), BodyPlan::Unsatisfiable { size: 1000 });
    assert_eq!(plan_body(Some("bytes=0-"), 0), BodyPlan::Unsatisfiable { size: 0 });
}

#[test]
fn a_range_nobody_can_read_leaves_a_small_file_whole() {
    assert_eq!(plan_body(Some("bytes=0-1,5-6"), 1000), BodyPlan::Full { size: 1000 });
}

#[test]
fn content_range_names_the_bytes_and_the_file_size() {
    assert_eq!(
        content_range(&BodyPlan::Partial { start: 0, end: 99, size: 1000 }).as_deref(),
        Some("bytes 0-99/1000")
    );
    assert_eq!(content_range(&BodyPlan::Unsatisfiable { size: 1000 }).as_deref(), Some("bytes */1000"));
    assert_eq!(content_range(&BodyPlan::Unsatisfiable { size: 0 }).as_deref(), Some("bytes */0"));
    assert_eq!(content_range(&BodyPlan::Full { size: 1000 }), None);
}

// ---------------------------------------------------------------------------
// mime_for_path
// ---------------------------------------------------------------------------

#[test]
fn every_known_extension_has_its_content_type() {
    let table = [
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("png", "image/png"),
        ("gif", "image/gif"),
        ("webp", "image/webp"),
        ("svg", "image/svg+xml"),
        ("bmp", "image/bmp"),
        ("mp4", "video/mp4"),
        ("m4v", "video/mp4"),
        ("webm", "video/webm"),
        ("mov", "video/quicktime"),
        ("mkv", "video/x-matroska"),
        ("mp3", "audio/mpeg"),
        ("flac", "audio/flac"),
        ("wav", "audio/wav"),
        ("aac", "audio/aac"),
        ("ogg", "audio/ogg"),
        ("m4a", "audio/mp4"),
        ("opus", "audio/ogg; codecs=opus"),
        ("pdf", "application/pdf"),
        ("txt", "text/plain; charset=utf-8"),
        ("json", "application/json"),
        ("xml", "application/xml"),
    ];
    for (extension, expected) in table {
        assert_eq!(mime_for_path(&format!("/media/file.{extension}")), expected, "{extension}");
    }
}

#[test]
fn the_extended_image_video_audio_and_text_extensions_have_their_content_type() {
    let table = [
        ("avif", "image/avif"),
        ("heic", "image/heic"),
        ("heif", "image/heif"),
        ("ico", "image/x-icon"),
        ("tif", "image/tiff"),
        ("tiff", "image/tiff"),
        ("avi", "video/x-msvideo"),
        ("wmv", "video/x-ms-wmv"),
        ("flv", "video/x-flv"),
        ("mpg", "video/mpeg"),
        ("mpeg", "video/mpeg"),
        ("ogv", "video/ogg"),
        ("3gp", "video/3gpp"),
        ("oga", "audio/ogg"),
        ("weba", "audio/webm"),
        ("wma", "audio/x-ms-wma"),
        ("aif", "audio/aiff"),
        ("aiff", "audio/aiff"),
        ("mka", "audio/x-matroska"),
        ("md", "text/plain; charset=utf-8"),
        ("log", "text/plain; charset=utf-8"),
        ("csv", "text/csv; charset=utf-8"),
        ("yml", "text/plain; charset=utf-8"),
        ("yaml", "text/plain; charset=utf-8"),
        ("ini", "text/plain; charset=utf-8"),
        ("conf", "text/plain; charset=utf-8"),
        ("toml", "text/plain; charset=utf-8"),
    ];
    for (extension, expected) in table {
        assert_eq!(mime_for_path(&format!("/media/file.{extension}")), expected, "{extension}");
    }
}

#[test]
fn the_extension_is_case_insensitive() {
    assert_eq!(mime_for_path("/media/CLIP.MP4"), "video/mp4");
    assert_eq!(mime_for_path("/media/Photo.JpG"), "image/jpeg");
}

#[test]
fn an_unknown_or_missing_extension_is_octet_stream() {
    assert_eq!(mime_for_path("/media/archive.xyz"), "application/octet-stream");
    assert_eq!(mime_for_path("/media/README"), "application/octet-stream");
    assert_eq!(mime_for_path("/media/trailing."), "application/octet-stream");
}

#[test]
fn a_dot_in_a_folder_name_is_not_an_extension() {
    assert_eq!(mime_for_path("/a.mp4/readme"), "application/octet-stream");
    assert_eq!(mime_for_path("/v1.2/clip.mkv"), "video/x-matroska");
}

#[test]
fn only_the_last_extension_counts() {
    assert_eq!(mime_for_path("/media/clip.mp4.txt"), "text/plain; charset=utf-8");
}

// ---------------------------------------------------------------------------
// CORS (electron/nas-stream-cors.test.js)
// ---------------------------------------------------------------------------

#[test]
fn cors_allows_any_origin_since_requests_carry_no_credentials() {
    let response = with_cors(MediaResponse::new(200));
    assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"));
}

#[test]
fn cors_exposes_the_range_headers_the_pdf_and_video_loaders_read() {
    let response = with_cors(MediaResponse::new(206));
    let exposed: Vec<&str> = response.header("Access-Control-Expose-Headers").unwrap().split(", ").collect();
    for name in ["Content-Range", "Content-Length", "Accept-Ranges"] {
        assert!(exposed.contains(&name), "{name} in {exposed:?}");
    }
    assert_eq!(response.header("Access-Control-Expose-Headers"), Some(EXPOSED_HEADERS));
}

#[test]
fn cors_keeps_the_status_the_headers_and_the_body() {
    let response = with_cors(
        MediaResponse::new(206).with_header("Content-Range", "bytes 0-0/10").with_header("Content-Type", "video/mp4").with_body(vec![7]),
    );
    assert_eq!(response.status, 206);
    assert_eq!(response.header("Content-Range"), Some("bytes 0-0/10"));
    assert_eq!(response.header("Content-Type"), Some("video/mp4"));
    assert_eq!(response.body, vec![7]);
}

#[test]
fn cors_applies_to_error_replies_so_the_page_can_read_why_a_load_failed() {
    for status in [400, 404, 416, 500] {
        let response = with_cors(MediaResponse::new(status).with_body(b"nope".to_vec()));
        assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"), "{status}");
    }
}

#[test]
fn cors_replaces_a_header_already_set_rather_than_duplicating_it() {
    let response = with_cors(MediaResponse::new(200).with_header("access-control-allow-origin", "http://other"));
    let count = response.headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("access-control-allow-origin")).count();
    assert_eq!(count, 1);
    assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"));
}

#[test]
fn the_preflight_is_answered_without_touching_the_nas() {
    let response = preflight_response();
    assert_eq!(response.status, 204);
    assert!(response.body.is_empty());
    assert_eq!(response.header("Access-Control-Allow-Origin"), Some("*"));
    assert_eq!(response.header("Access-Control-Allow-Methods"), Some("GET, HEAD"));
    assert_eq!(response.header("Access-Control-Allow-Headers"), Some("Range"));
    assert_eq!(response.header("Access-Control-Max-Age"), Some("600"));
}

// ---------------------------------------------------------------------------
// The request URL
// ---------------------------------------------------------------------------

fn target(path: &str, query: Option<&str>) -> StreamTarget {
    parse_stream_url(path, query).unwrap_or_else(|error| panic!("{path}: {error:?}"))
}

#[test]
fn the_first_segment_is_the_connection_and_the_rest_the_remote_path() {
    let parsed = target("/conn1/mnt/user/media/clip.mp4", None);
    assert_eq!(parsed.connection_id, "conn1");
    assert_eq!(parsed.remote_path, "/mnt/user/media/clip.mp4");
    assert!(!parsed.thumb);
    assert_eq!(parsed.requested_modified, None);
    assert!(!parsed.bust);
}

#[test]
fn the_path_is_percent_decoded_as_the_renderer_encodes_it() {
    assert_eq!(target("/conn1/media/a%20b/%23x%25.mp4", None).remote_path, "/media/a b/#x%.mp4");
    assert_eq!(target("/conn1/media/ni%C3%B1o%20%E2%82%AC.jpg", None).remote_path, "/media/ni\u{f1}o \u{20ac}.jpg");
    assert_eq!(target("/conn1/docs/what%3F.pdf", None).remote_path, "/docs/what?.pdf");
}

#[test]
fn every_path_the_renderer_can_build_round_trips() {
    for remote in ["/docs/a #1.pdf", "/docs/100%.pdf", "/docs/what?.pdf", "/docs/a&b=c.pdf", "/m/\u{1f3ac} clip.mp4", "/m/it's (1).mp4"] {
        let uri_path = format!("/conn1{}", media_support::encode_path(remote));
        assert_eq!(target(&uri_path, None).remote_path, remote);
    }
}

#[test]
fn the_connection_id_is_decoded_and_keeps_its_case() {
    assert_eq!(target("/Conn%2D1/x/y.mp4", None).connection_id, "Conn-1");
}

#[test]
fn the_query_carries_thumb_modified_and_bust() {
    let parsed = target("/conn1/m/p.jpg", Some("thumb=1&v=1700000000000&bust=3"));
    assert!(parsed.thumb);
    assert_eq!(parsed.requested_modified, Some(1_700_000_000_000.0));
    assert!(parsed.bust);
}

#[test]
fn only_thumb_equal_to_one_asks_for_a_thumbnail() {
    assert!(!target("/conn1/m/p.jpg", Some("thumb=0")).thumb);
    assert!(!target("/conn1/m/p.jpg", Some("thumb=true")).thumb);
    assert!(target("/conn1/m/p.jpg", Some("v=5&thumb=1")).thumb);
}

#[test]
fn a_bare_bust_still_busts() {
    assert!(target("/conn1/m/p.jpg", Some("bust")).bust);
    assert!(target("/conn1/m/p.jpg", Some("bust=")).bust);
}

#[test]
fn a_modified_time_that_is_not_a_number_is_no_modified_time() {
    for query in ["v=", "v=abc", "v=NaN", "v=Infinity", "thumb=1"] {
        assert_eq!(target("/conn1/m/p.jpg", Some(query)).requested_modified, None, "{query}");
    }
}

#[test]
fn a_connection_or_path_that_is_not_valid_is_refused() {
    for path in ["", "/", "/conn1", "//m/p.jpg", "/conn1/a/../b", "/conn1/%2E%2E/x", "/conn1/a%00b"] {
        assert_eq!(parse_stream_url(path, None), Err(UrlError::Invalid), "{path:?}");
    }
}

#[test]
fn a_broken_percent_escape_is_a_bad_encoding_not_a_server_error() {
    for path in ["/conn1/a%", "/conn1/a%zz", "/conn1/%ff", "/conn1/%E2%82", "/conn%/x"] {
        assert_eq!(parse_stream_url(path, None), Err(UrlError::BadEncoding), "{path:?}");
    }
}

// ---------------------------------------------------------------------------
// The protocol's identity
// ---------------------------------------------------------------------------

#[test]
fn the_protocol_is_the_scheme_webview2_serves_on_localhost() {
    assert_eq!(PROTOCOL_SCHEME, "nas-stream");
    assert_eq!(PROTOCOL_ORIGIN, "http://nas-stream.localhost");
}

#[test]
fn the_declared_commands_and_events_have_no_duplicates() {
    let mut commands: Vec<&str> = COMMANDS.to_vec();
    commands.sort_unstable();
    commands.dedup();
    assert_eq!(commands.len(), COMMANDS.len());
    let mut events: Vec<&str> = EVENTS.to_vec();
    events.sort_unstable();
    events.dedup();
    assert_eq!(events.len(), EVENTS.len());
}
