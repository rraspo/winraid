//! Acceptance tests for the pure parts of the backup: request validation,
//! local placement, the incremental skip rule and the payloads the renderer
//! receives (`backup:progress` and the `backup:run` result). Mirrors the
//! checks at the top of the `backup:run` handler and the per-file rules in
//! its loop.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use winraid_lib::backup::plan::*;

fn home() -> tempfile::TempDir {
    tempfile::tempdir().expect("temp dir")
}

fn config(dest: &Path) -> Value {
    json!({
        "sources": ["/mnt/user/media/Photos", "/mnt/user/media/Docs"],
        "localDest": dest.to_string_lossy(),
        "connectionId": "c1",
    })
}

// ---- request validation ----

#[test]
fn a_destination_inside_home_is_accepted_with_its_sources_in_order() {
    let home = home();
    let dest = home.path().join("Backups").join("nas");
    let request = parse_backup_request(&config(&dest), home.path()).expect("valid");
    assert_eq!(request.sources, ["/mnt/user/media/Photos", "/mnt/user/media/Docs"]);
    assert_eq!(request.local_dest, dest);
    assert_eq!(request.connection_id, "c1");
}

#[test]
fn the_destination_need_not_exist_yet() {
    let home = home();
    let dest = home.path().join("not-created-yet");
    assert!(!dest.exists());
    assert!(parse_backup_request(&config(&dest), home.path()).is_ok());
}

#[test]
fn the_home_folder_itself_is_not_a_valid_destination() {
    let home = home();
    assert_eq!(parse_backup_request(&config(home.path()), home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_folder_outside_home_is_refused() {
    let home = home();
    let elsewhere = tempfile::tempdir().expect("another temp dir");
    assert_eq!(parse_backup_request(&config(elsewhere.path()), home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_sibling_whose_name_starts_like_home_is_refused() {
    let home = home();
    let sibling = PathBuf::from(format!("{}-evil", home.path().display())).join("data");
    assert_eq!(parse_backup_request(&config(&sibling), home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_destination_that_climbs_out_of_home_is_refused() {
    let home = home();
    let sneaky = home.path().join("Backups").join("..").join("..").join("elsewhere");
    assert_eq!(parse_backup_request(&config(&sneaky), home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_destination_that_climbs_and_comes_back_inside_is_accepted() {
    let home = home();
    let tidy = home.path().join("Backups").join("..").join("Other");
    assert!(parse_backup_request(&config(&tidy), home.path()).is_ok());
}

#[test]
fn a_missing_or_blank_destination_is_refused() {
    let home = home();
    for bad in [json!(null), json!(""), json!("   "), json!(7), json!(["x"])] {
        let request = json!({ "sources": [], "localDest": bad, "connectionId": "c1" });
        assert_eq!(parse_backup_request(&request, home.path()), Err(INVALID_DESTINATION.to_string()), "{bad}");
    }
    let without = json!({ "sources": [], "connectionId": "c1" });
    assert_eq!(parse_backup_request(&without, home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_relative_destination_is_refused() {
    let home = home();
    let request = json!({ "sources": [], "localDest": "Backups/nas", "connectionId": "c1" });
    assert_eq!(parse_backup_request(&request, home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn a_missing_connection_id_is_refused() {
    let home = home();
    let dest = home.path().join("Backups");
    for bad in [json!(null), json!(""), json!(5)] {
        let request = json!({ "sources": [], "localDest": dest.to_string_lossy(), "connectionId": bad });
        assert_eq!(parse_backup_request(&request, home.path()), Err(CONNECTION_ID_REQUIRED.to_string()), "{bad}");
    }
}

#[test]
fn the_destination_is_checked_before_the_connection_id() {
    let home = home();
    let request = json!({ "sources": [], "localDest": "", "connectionId": "" });
    assert_eq!(parse_backup_request(&request, home.path()), Err(INVALID_DESTINATION.to_string()));
}

#[test]
fn sources_must_be_a_list_of_strings() {
    let home = home();
    let dest = home.path().join("Backups").to_string_lossy().to_string();
    for bad in [json!(null), json!("/mnt/user/media"), json!({ "0": "/x" }), json!([1, 2]), json!(["/x", null])] {
        let request = json!({ "sources": bad, "localDest": dest, "connectionId": "c1" });
        assert_eq!(parse_backup_request(&request, home.path()), Err(INVALID_SOURCES.to_string()), "{bad}");
    }
    let missing = json!({ "localDest": dest, "connectionId": "c1" });
    assert_eq!(parse_backup_request(&missing, home.path()), Err(INVALID_SOURCES.to_string()));
}

#[test]
fn an_empty_source_list_is_a_valid_run_that_does_nothing() {
    let home = home();
    let request = json!({ "sources": [], "localDest": home.path().join("B").to_string_lossy(), "connectionId": "c1" });
    assert_eq!(parse_backup_request(&request, home.path()).unwrap().sources, Vec::<String>::new());
}

#[test]
fn the_refusal_messages_are_the_ones_the_electron_build_shows() {
    assert_eq!(INVALID_DESTINATION, "invalid destination");
    assert_eq!(CONNECTION_ID_REQUIRED, "connectionId is required.");
    assert_eq!(OUTSIDE_DESTINATION, "Path outside destination \u{2014} skipped.");
    assert_eq!(MTIME_TOLERANCE_SECS, 1);
}

// ---- where a file lands ----

#[test]
fn a_source_is_mirrored_under_its_last_segment() {
    assert_eq!(source_base_name("/mnt/user/media/Photos"), "Photos");
    assert_eq!(source_base_name("/mnt/user/media/Photos/"), "Photos");
    assert_eq!(source_base_name("/Photos"), "Photos");
    assert_eq!(source_base_name("Photos"), "Photos");
}

#[test]
fn a_source_with_no_last_segment_is_mirrored_under_backup() {
    assert_eq!(source_base_name("/"), "backup");
    assert_eq!(source_base_name(""), "backup");
    assert_eq!(source_base_name("///"), "backup");
}

#[test]
fn a_file_lands_under_the_destination_at_its_relative_path() {
    let home = home();
    let dest = home.path().join("Backups");
    assert_eq!(local_path_for(&dest, "Photos/2024/a.jpg").unwrap(), dest.join("Photos").join("2024").join("a.jpg"));
    assert_eq!(local_path_for(&dest, "Photos/cover.jpg").unwrap(), dest.join("Photos").join("cover.jpg"));
}

#[test]
fn empty_segments_are_ignored() {
    let home = home();
    let dest = home.path().join("Backups");
    assert_eq!(local_path_for(&dest, "Photos//a.jpg").unwrap(), dest.join("Photos").join("a.jpg"));
}

#[test]
fn names_with_spaces_and_non_ascii_characters_are_kept() {
    let home = home();
    let dest = home.path().join("Backups");
    let expected = dest.join("Fotos de verano").join("ni\u{f1}os (1).jpg");
    assert_eq!(local_path_for(&dest, "Fotos de verano/ni\u{f1}os (1).jpg").unwrap(), expected);
}

#[test]
fn a_path_that_climbs_out_of_the_destination_is_refused() {
    let home = home();
    let dest = home.path().join("Backups");
    for rel in ["../escape.txt", "Photos/../../escape.txt", "Photos/..", "./a.txt"] {
        assert_eq!(local_path_for(&dest, rel), Err(OUTSIDE_DESTINATION.to_string()), "{rel}");
    }
}

#[test]
fn names_that_are_unsafe_on_windows_are_refused_on_every_platform() {
    let home = home();
    let dest = home.path().join("Backups");
    for rel in ["Photos/C:evil.txt", "Photos\\..\\..\\x.txt", "Photos/a\\b.txt", "Photos/bad\nname.txt", "Photos/a\u{0}b"] {
        assert_eq!(local_path_for(&dest, rel), Err(OUTSIDE_DESTINATION.to_string()), "{rel:?}");
    }
}

#[test]
fn an_empty_relative_path_is_refused() {
    let home = home();
    let dest = home.path().join("Backups");
    assert!(local_path_for(&dest, "").is_err());
    assert!(local_path_for(&dest, "/").is_err());
}

// ---- the incremental rule ----

fn local(size: u64, mtime_secs: u64) -> Option<LocalFileState> {
    Some(LocalFileState { size, mtime_secs })
}

#[test]
fn no_local_copy_means_download() {
    assert!(!is_up_to_date(None, 100, 1_700_000_000));
}

#[test]
fn the_same_size_and_time_is_up_to_date() {
    assert!(is_up_to_date(local(100, 1_700_000_000), 100, 1_700_000_000));
}

#[test]
fn a_second_of_difference_either_way_is_tolerated() {
    assert!(is_up_to_date(local(100, 1_700_000_001), 100, 1_700_000_000));
    assert!(is_up_to_date(local(100, 1_699_999_999), 100, 1_700_000_000));
}

#[test]
fn two_seconds_of_difference_is_a_change() {
    assert!(!is_up_to_date(local(100, 1_700_000_002), 100, 1_700_000_000));
    assert!(!is_up_to_date(local(100, 1_699_999_998), 100, 1_700_000_000));
}

#[test]
fn a_different_size_is_a_change_whatever_the_time() {
    assert!(!is_up_to_date(local(99, 1_700_000_000), 100, 1_700_000_000));
    assert!(!is_up_to_date(local(101, 1_700_000_000), 100, 1_700_000_000));
}

#[test]
fn a_server_that_reports_no_mtime_compares_by_size_alone() {
    assert!(is_up_to_date(local(100, 1_234_567), 100, 0));
    assert!(!is_up_to_date(local(99, 1_234_567), 100, 0));
}

#[test]
fn an_empty_file_that_matches_is_up_to_date() {
    assert!(is_up_to_date(local(0, 1_700_000_000), 0, 1_700_000_000));
}

// ---- payloads ----

fn stats_with_errors() -> BackupStats {
    BackupStats {
        files: 3,
        skipped: 1,
        bytes: 3000,
        total_bytes: 4096,
        errors: vec![
            BackupError { source: Some("/mnt/user/media/Docs".into()), file: None, error: "No such file".into() },
            BackupError { source: None, file: Some("Photos/a.jpg".into()), error: "Permission denied".into() },
        ],
    }
}

#[test]
fn stats_serialise_with_the_keys_the_renderer_reads() {
    assert_eq!(
        serde_json::to_value(stats_with_errors()).unwrap(),
        json!({
            "files": 3,
            "skipped": 1,
            "bytes": 3000,
            "totalBytes": 4096,
            "errors": [
                { "source": "/mnt/user/media/Docs", "error": "No such file" },
                { "file": "Photos/a.jpg", "error": "Permission denied" }
            ]
        })
    );
}

#[test]
fn fresh_stats_are_all_zero_with_no_errors() {
    assert_eq!(
        serde_json::to_value(BackupStats::default()).unwrap(),
        json!({ "files": 0, "skipped": 0, "bytes": 0, "totalBytes": 0, "errors": [] })
    );
}

#[test]
fn a_file_event_carries_the_file_its_status_and_the_stats() {
    for (status, text) in [(FileStatus::Skipped, "skipped"), (FileStatus::Done, "done"), (FileStatus::Error, "error")] {
        let event = BackupProgress { file: Some("Photos/a.jpg".into()), status: Some(status), stats: BackupStats::default() };
        let payload = event.payload();
        assert_eq!(payload["file"], json!("Photos/a.jpg"));
        assert_eq!(payload["status"], json!(text));
        assert_eq!(payload["stats"], serde_json::to_value(BackupStats::default()).unwrap());
    }
}

#[test]
fn a_source_or_final_event_has_a_null_file_and_no_status_key() {
    let event = BackupProgress { file: None, status: None, stats: stats_with_errors() };
    let payload = event.payload();
    assert_eq!(payload["file"], Value::Null);
    assert!(payload.as_object().unwrap().get("status").is_none());
    assert_eq!(payload["stats"]["totalBytes"], json!(4096));
}

#[test]
fn a_finished_run_answers_ok_with_its_stats() {
    assert_eq!(
        BackupOutcome::Finished(stats_with_errors()).payload(),
        json!({ "ok": true, "stats": serde_json::to_value(stats_with_errors()).unwrap() })
    );
}

#[test]
fn a_refused_run_answers_not_ok_with_the_reason() {
    assert_eq!(
        BackupOutcome::Refused("invalid destination".into()).payload(),
        json!({ "ok": false, "error": "invalid destination" })
    );
}
