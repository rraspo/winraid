//! Acceptance tests for the pure size-scan pieces, mirroring
//! `electron/size-tools.test.js`, plus the listing rules of `_readChildren`,
//! the event payloads and the request checks of the size handlers.
//!
//! Pinned fixes: `du -x`, mount points flagged as separate mounts, and a
//! failed folder carrying a status instead of a silent 0 B.

use std::collections::HashSet;

use serde_json::{json, Value};
use winraid_lib::remote::{DirItem, FileAttrs, S_IFDIR, S_IFLNK, S_IFREG};
use winraid_lib::size::scan::{
    outcome_payload, parse_scan_args, scan_error_message, scan_root, ScanError, SizeEvent,
};
use winraid_lib::size::tools::*;

fn set(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn mounts(targets: &[&str]) -> Vec<String> {
    targets.iter().map(|target| target.to_string()).collect()
}

fn child(name: &str, path: &str, is_dir: bool, size_bytes: u64) -> Child {
    Child { name: name.to_string(), path: path.to_string(), is_dir, size_bytes }
}

fn item(name: &str, mode: Option<u32>, size: Option<u64>) -> DirItem {
    DirItem { filename: name.to_string(), attrs: FileAttrs { mode, size, ..FileAttrs::default() } }
}

// ---- pickSizeTool ----

#[test]
fn picks_the_faster_tool_when_available() {
    assert_eq!(pick_size_tool(&set(&["diskus", "du"])), SizeTool::Diskus);
}

#[test]
fn falls_back_to_du_when_only_du_is_present() {
    assert_eq!(pick_size_tool(&set(&["du"])), SizeTool::Du);
}

#[test]
fn falls_back_to_du_when_nothing_or_an_unknown_tool_is_present() {
    assert_eq!(pick_size_tool(&set(&[])), SizeTool::Du);
    assert_eq!(pick_size_tool(&set(&["ncdu"])), SizeTool::Du);
}

#[test]
fn tools_are_listed_fastest_first_with_du_last() {
    assert_eq!(SIZE_TOOLS, [SizeTool::Diskus, SizeTool::Du]);
    assert_eq!(SizeTool::Diskus.name(), "diskus");
    assert_eq!(SizeTool::Du.name(), "du");
}

// ---- sizeCommand ----

#[test]
fn du_runs_in_kilobytes_and_stays_on_one_filesystem() {
    assert_eq!(size_command(SizeTool::Du, "/mnt/data").unwrap(), "du -skx '/mnt/data'");
}

#[test]
fn diskus_runs_in_bytes() {
    assert_eq!(size_command(SizeTool::Diskus, "/mnt/data").unwrap(), "diskus -b '/mnt/data'");
}

#[test]
fn single_quotes_in_the_path_are_escaped() {
    assert_eq!(size_command(SizeTool::Du, "/mnt/a'b").unwrap(), "du -skx '/mnt/a'\\''b'");
}

#[test]
fn shell_metacharacters_in_a_path_stay_inside_the_quotes() {
    let command = size_command(SizeTool::Du, "/mnt/$(reboot);`id` & x").unwrap();
    assert_eq!(command, "du -skx '/mnt/$(reboot);`id` & x'");
}

#[test]
fn a_path_with_a_control_character_is_refused_not_run() {
    assert!(size_command(SizeTool::Du, "/mnt/a\nb").is_err());
    assert!(size_command(SizeTool::Diskus, "/mnt/a\u{0}b").is_err());
}

#[test]
fn the_mount_table_is_read_with_cat() {
    assert_eq!(MOUNTS_COMMAND, "cat /proc/mounts");
}

// ---- parseMounts ----

const PROC_MOUNTS: &str = "/dev/sda2 / ext4 rw,relatime 0 0\n\
proc /proc proc rw,nosuid 0 0\n\
systemd-1 /mnt/nas autofs rw,relatime 0 0\n\
nas.local:/mnt/user/media /mnt/nas nfs rw,relatime 0 0\n\
/dev/loop1 /snap/core22/2437 squashfs ro 0 0\n\
/dev/sdb1 /mnt/my\\040disk ext4 rw 0 0";

#[test]
fn parses_the_unique_mount_targets_in_first_seen_order() {
    assert_eq!(parse_mounts(PROC_MOUNTS), ["/", "/proc", "/mnt/nas", "/snap/core22/2437", "/mnt/my disk"]);
}

#[test]
fn empty_mount_output_has_no_targets() {
    assert!(parse_mounts("").is_empty());
}

#[test]
fn decodes_tab_newline_and_backslash_escapes() {
    let output = "/dev/a /mnt/tab\\011x ext4 rw 0 0\n/dev/b /mnt/back\\134slash ext4 rw 0 0\n";
    assert_eq!(parse_mounts(output), ["/mnt/tab\tx", "/mnt/back\\slash"]);
}

#[test]
fn skips_blank_and_one_field_lines() {
    assert_eq!(parse_mounts("\n   \nlonely\n/dev/a /data ext4 rw 0 0\n\n"), ["/data"]);
}

// ---- isMountPoint ----

#[test]
fn a_listed_mount_target_is_a_mount_point() {
    let table = mounts(&["/", "/proc", "/mnt/nas"]);
    assert!(is_mount_point("/mnt/nas", &table));
}

#[test]
fn a_trailing_slash_is_ignored() {
    let table = mounts(&["/", "/proc", "/mnt/nas"]);
    assert!(is_mount_point("/mnt/nas/", &table));
    assert!(is_mount_point("/mnt/nas//", &table));
}

#[test]
fn a_plain_folder_is_not_a_mount_point() {
    let table = mounts(&["/", "/proc", "/mnt/nas"]);
    assert!(!is_mount_point("/mnt", &table));
    assert!(!is_mount_point("/mnt/nas/sub", &table));
}

#[test]
fn the_root_is_a_mount_point_when_listed() {
    assert!(is_mount_point("/", &mounts(&["/"])));
}

// ---- toolForPath ----

#[test]
fn diskus_stays_when_no_other_filesystem_is_mounted_below() {
    assert_eq!(tool_for_path(SizeTool::Diskus, "/home", &mounts(&["/", "/mnt/nas"])), SizeTool::Diskus);
}

#[test]
fn diskus_becomes_du_when_another_filesystem_is_mounted_below() {
    assert_eq!(tool_for_path(SizeTool::Diskus, "/mnt", &mounts(&["/", "/mnt/nas"])), SizeTool::Du);
}

#[test]
fn a_sibling_sharing_a_prefix_is_not_below_the_path() {
    assert_eq!(tool_for_path(SizeTool::Diskus, "/mn", &mounts(&["/", "/mnt/nas"])), SizeTool::Diskus);
}

#[test]
fn du_stays_du() {
    assert_eq!(tool_for_path(SizeTool::Du, "/mnt", &mounts(&["/", "/mnt/nas"])), SizeTool::Du);
}

#[test]
fn sizing_the_root_with_diskus_switches_to_du_when_anything_else_is_mounted() {
    assert_eq!(tool_for_path(SizeTool::Diskus, "/", &mounts(&["/", "/proc"])), SizeTool::Du);
    assert_eq!(tool_for_path(SizeTool::Diskus, "/", &mounts(&["/"])), SizeTool::Diskus);
}

#[test]
fn a_trailing_slash_on_the_path_does_not_hide_a_mount_below() {
    assert_eq!(tool_for_path(SizeTool::Diskus, "/mnt/", &mounts(&["/", "/mnt/nas"])), SizeTool::Du);
}

// ---- parseSizeKb ----

#[test]
fn parses_du_tab_separated_output_as_kilobytes() {
    assert_eq!(parse_size_kb(SizeTool::Du, "1024\t/mnt/data"), Some(1024));
}

#[test]
fn parses_busybox_du_space_separated_output() {
    assert_eq!(parse_size_kb(SizeTool::Du, "512   /mnt/data"), Some(512));
}

#[test]
fn parses_a_diskus_byte_count_into_kilobytes() {
    assert_eq!(parse_size_kb(SizeTool::Diskus, "1048576"), Some(1024));
}

#[test]
fn strips_thousands_separators_from_diskus_output() {
    assert_eq!(parse_size_kb(SizeTool::Diskus, "1,048,576"), Some(1024));
}

#[test]
fn human_readable_diskus_output_is_rejected_to_force_the_du_fallback() {
    assert_eq!(parse_size_kb(SizeTool::Diskus, "1.85 GB (1985 bytes)"), None);
}

#[test]
fn empty_output_is_not_a_size() {
    assert_eq!(parse_size_kb(SizeTool::Du, ""), None);
    assert_eq!(parse_size_kb(SizeTool::Diskus, "   "), None);
}

#[test]
fn only_the_first_line_counts() {
    assert_eq!(parse_size_kb(SizeTool::Du, "64\t/a\n128\t/b\n"), Some(64));
    assert_eq!(parse_size_kb(SizeTool::Diskus, "2048\nignored"), Some(2));
}

#[test]
fn an_error_message_is_not_a_size() {
    assert_eq!(parse_size_kb(SizeTool::Du, "du: cannot read directory '/x': Permission denied"), None);
    assert_eq!(parse_size_kb(SizeTool::Diskus, "diskus: not found"), None);
}

#[test]
fn diskus_bytes_round_to_the_nearest_kilobyte_halves_up() {
    assert_eq!(parse_size_kb(SizeTool::Diskus, "1536"), Some(2));
    assert_eq!(parse_size_kb(SizeTool::Diskus, "512"), Some(1));
    assert_eq!(parse_size_kb(SizeTool::Diskus, "511"), Some(0));
}

#[test]
fn a_bare_separator_is_not_a_diskus_size() {
    assert_eq!(parse_size_kb(SizeTool::Diskus, ","), None);
}

#[test]
fn a_du_total_of_zero_is_a_real_size() {
    assert_eq!(parse_size_kb(SizeTool::Du, "0\t/mnt/empty"), Some(0));
}

// ---- probeCommand / parseProbe ----

#[test]
fn the_probe_echoes_each_present_tool() {
    assert_eq!(
        probe_command(),
        "command -v diskus >/dev/null 2>&1 && echo diskus; command -v du >/dev/null 2>&1 && echo du"
    );
}

#[test]
fn parses_probe_output_into_a_set_of_names() {
    assert_eq!(parse_probe("diskus\ndu\n"), set(&["diskus", "du"]));
    assert_eq!(parse_probe(""), set(&[]));
    assert_eq!(parse_probe("  du \r\n\n"), set(&["du"]));
}

// ---- ignored names and the listing ----

#[test]
fn nas_metadata_and_dot_names_are_ignored() {
    for name in ["@eaDir", "#recycle", ".@__thumb", ".git", ".hidden", "."] {
        assert!(is_ignored_name(name), "{name} is ignored");
    }
    for name in ["Photos", "eaDir", "recycle", "a.b", "@other"] {
        assert!(!is_ignored_name(name), "{name} is scanned");
    }
}

#[test]
fn children_come_from_the_listing_with_type_size_and_path() {
    let items = [
        item("Docs", Some(S_IFDIR | 0o755), Some(4096)),
        item("clip.mp4", Some(S_IFREG | 0o644), Some(20480)),
        item("@eaDir", Some(S_IFDIR | 0o755), Some(4096)),
        item(".hidden", Some(S_IFREG | 0o644), Some(1)),
        item("#recycle", Some(S_IFDIR | 0o755), Some(4096)),
    ];
    assert_eq!(
        children_from_listing("/mnt/data", &items),
        [child("Docs", "/mnt/data/Docs", true, 4096), child("clip.mp4", "/mnt/data/clip.mp4", false, 20480)]
    );
}

#[test]
fn a_symlink_lists_as_a_file_so_the_renderer_never_drills_into_it() {
    let items = [item("latest", Some(S_IFLNK | 0o777), Some(11))];
    let children = children_from_listing("/mnt/data", &items);
    assert_eq!(children, [child("latest", "/mnt/data/latest", false, 11)]);
}

#[test]
fn paths_join_without_doubling_slashes() {
    let items = [item("Docs", Some(S_IFDIR), Some(0))];
    assert_eq!(children_from_listing("/", &items)[0].path, "/Docs");
    assert_eq!(children_from_listing("/mnt/data/", &items)[0].path, "/mnt/data/Docs");
    assert_eq!(children_from_listing("/mnt/data///", &items)[0].path, "/mnt/data/Docs");
}

#[test]
fn a_missing_mode_or_size_means_an_empty_file() {
    let items = [item("odd", None, None)];
    assert_eq!(children_from_listing("/x", &items), [child("odd", "/x/odd", false, 0)]);
}

#[test]
fn an_entry_without_a_name_is_dropped() {
    let items = [item("", Some(S_IFDIR), Some(0)), item("ok", Some(S_IFDIR), Some(0))];
    assert_eq!(children_from_listing("/x", &items).len(), 1);
}

#[test]
fn listing_order_is_kept() {
    let items = [item("b", Some(S_IFDIR), None), item("a", Some(S_IFDIR), None), item("c", Some(S_IFREG), None)];
    let names: Vec<String> = children_from_listing("/x", &items).into_iter().map(|entry| entry.name).collect();
    assert_eq!(names, ["b", "a", "c"]);
}

// ---- levelEntry ----

#[test]
fn directories_and_files_are_told_apart_so_only_folders_are_drilled() {
    let table = mounts(&["/mnt/nas"]);
    assert_eq!(
        serde_json::to_value(level_entry(&child("etc", "/etc", true, 4096), &table)).unwrap(),
        json!({ "name": "etc", "path": "/etc", "type": "dir", "sizeKb": 0 })
    );
    assert_eq!(
        serde_json::to_value(level_entry(&child("vmlinuz", "/vmlinuz", false, 20480), &table)).unwrap(),
        json!({ "name": "vmlinuz", "path": "/vmlinuz", "type": "file", "sizeKb": 20 })
    );
}

#[test]
fn a_foreign_mount_point_keeps_the_mount_status() {
    let table = mounts(&["/mnt/nas"]);
    assert_eq!(
        serde_json::to_value(level_entry(&child("nas", "/mnt/nas", true, 0), &table)).unwrap(),
        json!({ "name": "nas", "path": "/mnt/nas", "type": "dir", "sizeKb": 0, "status": "mount" })
    );
}

#[test]
fn a_file_at_a_mount_path_is_still_just_a_file() {
    let entry = level_entry(&child("nas", "/mnt/nas", false, 0), &mounts(&["/mnt/nas"]));
    assert_eq!(entry.status, None);
}

#[test]
fn file_sizes_round_to_the_nearest_kilobyte_halves_up() {
    let sizes: Vec<u64> = [0u64, 511, 512, 1024, 1536]
        .iter()
        .map(|bytes| level_entry(&child("f", "/f", false, *bytes), &[]).size_kb)
        .collect();
    assert_eq!(sizes, [0, 0, 1, 1, 2]);
}

#[test]
fn a_failed_folder_is_flagged_with_zero_size() {
    let entry = failed_entry(&child("Private", "/mnt/data/Private", true, 4096));
    assert_eq!(
        serde_json::to_value(entry).unwrap(),
        json!({ "name": "Private", "path": "/mnt/data/Private", "type": "dir", "sizeKb": 0, "status": "failed" })
    );
}

#[test]
fn a_sized_folder_carries_no_status() {
    let entry = sized_entry(&child("Docs", "/mnt/data/Docs", true, 4096), 512);
    assert_eq!(
        serde_json::to_value(entry).unwrap(),
        json!({ "name": "Docs", "path": "/mnt/data/Docs", "type": "dir", "sizeKb": 512 })
    );
}

// ---- events ----

fn level_entry_json(name: &str, size_kb: u64) -> LevelEntry {
    sized_entry(&child(name, &format!("/mnt/data/{name}"), true, 0), size_kb)
}

#[test]
fn events_use_the_push_channels_the_renderer_listens_on() {
    let level = SizeEvent::Level { connection_id: "c1".into(), parent_path: "/".into(), entries: vec![] };
    let progress = SizeEvent::Progress { connection_id: "c1".into(), path: "/".into(), count: 0, elapsed_ms: 0 };
    let done = SizeEvent::Done { connection_id: "c1".into(), total_folders: 0, elapsed_ms: 0 };
    let error = SizeEvent::Error { connection_id: "c1".into(), error: "x".into() };
    assert_eq!(
        [level.channel(), progress.channel(), done.channel(), error.channel()],
        ["size:level", "size:progress", "size:done", "size:error"]
    );
}

#[test]
fn event_payloads_are_camel_case_objects() {
    let level = SizeEvent::Level {
        connection_id: "c1".into(),
        parent_path: "/mnt/data".into(),
        entries: vec![level_entry_json("Docs", 7)],
    };
    assert_eq!(
        level.payload(),
        json!({
            "connectionId": "c1",
            "parentPath": "/mnt/data",
            "entries": [{ "name": "Docs", "path": "/mnt/data/Docs", "type": "dir", "sizeKb": 7 }]
        })
    );
    let progress = SizeEvent::Progress { connection_id: "c1".into(), path: "/mnt/data".into(), count: 3, elapsed_ms: 250 };
    assert_eq!(progress.payload(), json!({ "connectionId": "c1", "path": "/mnt/data", "count": 3, "elapsedMs": 250 }));
    let done = SizeEvent::Done { connection_id: "c1".into(), total_folders: 3, elapsed_ms: 900 };
    assert_eq!(done.payload(), json!({ "connectionId": "c1", "totalFolders": 3, "elapsedMs": 900 }));
    let error = SizeEvent::Error { connection_id: "c1".into(), error: "Could not read /x: Permission denied".into() };
    assert_eq!(error.payload(), json!({ "connectionId": "c1", "error": "Could not read /x: Permission denied" }));
}

// ---- handler helpers ----

#[test]
fn outcomes_are_the_ok_payloads_the_handlers_return() {
    assert_eq!(outcome_payload(&Ok(())), json!({ "ok": true }));
    assert_eq!(
        outcome_payload(&Err(ScanError("Connection unavailable".to_string()))),
        json!({ "ok": false, "error": "Connection unavailable" })
    );
}

#[test]
fn a_failed_read_names_the_folder_and_the_reason() {
    let message = scan_error_message("/mnt/data/Private", "Permission denied");
    assert_eq!(message, "Could not read /mnt/data/Private: Permission denied");
}

#[test]
fn the_scan_root_is_the_configured_path_without_trailing_slashes() {
    assert_eq!(scan_root(Some("/mnt/user/media/")), "/mnt/user/media");
    assert_eq!(scan_root(Some("/mnt/user/media")), "/mnt/user/media");
    assert_eq!(scan_root(Some("///")), "/");
    assert_eq!(scan_root(Some("")), "/");
    assert_eq!(scan_root(None), "/");
}

#[test]
fn scan_arguments_need_a_non_blank_connection_id() {
    for bad in [json!(null), json!(""), json!("   "), json!(42)] {
        assert_eq!(parse_scan_args(&[bad], false), Err("Invalid connectionId".to_string()));
    }
    assert_eq!(parse_scan_args(&[], false), Err("Invalid connectionId".to_string()));
    let parsed = parse_scan_args(&[json!("c1")], false).unwrap();
    assert_eq!((parsed.connection_id.as_str(), parsed.sub_root), ("c1", None));
}

#[test]
fn drill_arguments_need_a_sub_root_that_is_a_valid_remote_path() {
    let id = json!("c1");
    for bad in [Value::Null, json!(""), json!("  "), json!(7)] {
        assert_eq!(parse_scan_args(&[id.clone(), bad], true), Err("Invalid subRoot".to_string()));
    }
    for bad in [json!("relative/path"), json!("/a/../b"), json!("/a\u{0}b")] {
        assert_eq!(parse_scan_args(&[id.clone(), bad], true), Err("Invalid remote path".to_string()));
    }
    let parsed = parse_scan_args(&[id.clone(), json!("/mnt/data/Docs/")], true).unwrap();
    assert_eq!(parsed.sub_root.as_deref(), Some("/mnt/data/Docs"));
    let root = parse_scan_args(&[id, json!("/")], true).unwrap();
    assert_eq!(root.sub_root.as_deref(), Some("/"));
}

#[test]
fn a_drill_checks_the_connection_id_before_the_sub_root() {
    assert_eq!(parse_scan_args(&[json!(""), json!("/x")], true), Err("Invalid connectionId".to_string()));
}
