//! Acceptance tests for listing one remote folder: the find command and its
//! parser and the readdir fallback (mirroring `electron/remote-list.test.js`
//! and the readdir and find cases of `electron/trash-listings.test.js`), the
//! browser ordering and the find-then-readdir choice of the `remote:list`
//! handler, and the paged listing that keeps a 50,000-entry folder from being
//! built in one piece.

mod remote_common;

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex};

use remote_common::*;
use serde_json::Value;
use winraid_lib::remote::listing::{
    compare_names, list_command, list_directory, list_directory_paged, parse_list_output, readdir_entries,
    sort_for_browser, EntryAttrs, EntryType, ListPage, RemoteEntry,
};
use winraid_lib::remote::{DirItem, FileAttrs, SessionErrorKind};

const MEDIA: &str = "/mnt/user/media";

fn plain(name: &str, entry_type: EntryType, size: u64, modified: i64) -> RemoteEntry {
    RemoteEntry { name: name.into(), entry_type, size, modified, attrs: None }
}

fn item(filename: &str, mode: u32, size: u64, mtime: u64) -> DirItem {
    DirItem {
        filename: filename.into(),
        attrs: FileAttrs { mode: Some(mode), size: Some(size), uid: Some(1000), gid: Some(1000), atime: None, mtime: Some(mtime) },
    }
}

fn keys(entry: &RemoteEntry) -> Vec<String> {
    match serde_json::to_value(entry).unwrap() {
        Value::Object(map) => map.keys().cloned().collect(),
        other => panic!("entry serialised to {other}"),
    }
}

fn names(entries: &[RemoteEntry]) -> Vec<String> {
    entries.iter().map(|entry| entry.name.clone()).collect()
}

// ---------------------------------------------------------------------------
// remote-list.test.js: listCommand
// ---------------------------------------------------------------------------

// 'uses a single find -printf — no per-file stat loop'
#[test]
fn uses_a_single_find_printf_with_no_per_file_stat_loop() {
    let command = list_command("/media").unwrap();
    assert!(command.contains("find -L '/media'"), "{command}");
    assert!(command.contains("-printf"));
    assert!(!command.contains("while"));
    assert!(!command.contains("stat "));
    assert!(!command.contains("basename"));
}

// 'escapes single quotes in the path'
#[test]
fn list_command_escapes_single_quotes_in_the_path() {
    assert!(list_command("/a'b").unwrap().contains("'/a'\\''b'"));
}

#[test]
fn list_command_carries_every_column_and_noise_filter() {
    let command = list_command("/media").unwrap();
    assert!(command.contains("-mindepth 1 -maxdepth 1"));
    for filter in ["-not -name '.*'", "-not -name '@eaDir'", "-not -name '#recycle'", "-not -name '.@__thumb'"] {
        assert!(command.contains(filter), "missing {filter}");
    }
    assert!(command.contains("'%y\\t%s\\t%T@\\t%f\\t%m\\t%u\\t%g\\t%U\\t%G\\t%l\\n'"), "{command}");
}

#[test]
fn list_command_refuses_a_path_it_cannot_quote() {
    assert!(list_command("/media/a\nb").is_err());
    assert!(list_command("/media/a\u{0}b").is_err());
}

#[test]
fn list_command_never_lets_the_path_reach_the_shell() {
    for evil in ["/media/$(reboot)", "/media/`reboot`", "/media/a;reboot", "/media/x' ; reboot ; '"] {
        assert!(!outside_quotes(&list_command(evil).unwrap()).contains("reboot"), "{evil}");
    }
}

// ---------------------------------------------------------------------------
// remote-list.test.js: parseListOutput
// ---------------------------------------------------------------------------

// 'parses type/size/mtime(epoch)/name tab rows'
#[test]
fn parses_type_size_mtime_name_tab_rows() {
    let out = "d\t4096\t1700000000.5\tDocuments\nf\t1024\t1700000100\treadme.txt\n";
    assert_eq!(
        parse_list_output(out),
        vec![
            plain("Documents", EntryType::Dir, 4096, 1_700_000_000_500),
            plain("readme.txt", EntryType::File, 1024, 1_700_000_100_000),
        ]
    );
}

// 'treats non-d types (symlinks, etc.) as files'
#[test]
fn treats_non_d_types_as_files() {
    assert_eq!(parse_list_output("l\t10\t0\tlink\n")[0].entry_type, EntryType::File);
}

// 'skips malformed and empty lines'
#[test]
fn skips_malformed_and_empty_lines() {
    assert_eq!(parse_list_output("garbage\n\nf\t1\t1\tok\n").len(), 1);
}

// 'handles empty output'
#[test]
fn handles_empty_output() {
    assert_eq!(parse_list_output(""), vec![]);
}

// 'keeps names containing spaces intact'
#[test]
fn keeps_names_containing_spaces_intact() {
    assert_eq!(parse_list_output("f\t5\t0\tmy file.txt\n")[0].name, "my file.txt");
}

#[test]
fn skips_a_dot_name_and_defaults_unparseable_numbers_to_zero() {
    let out = parse_list_output("d\t4096\t1\t.\nf\tabc\txyz\tweird.bin\n");
    assert_eq!(out, vec![plain("weird.bin", EntryType::File, 0, 0)]);
}

// ---------------------------------------------------------------------------
// remote-list.test.js: parseListOutput — widened format
// ---------------------------------------------------------------------------

const FILE_LINE: &str = "f\t1024\t1700000000\treadme.txt\t644\talice\tstaff\t1000\t1000\t\n";
const DIR_LINE: &str = "d\t4096\t1700000050\tDocuments\t755\talice\tstaff\t1000\t1000\t\n";
const SYMLINK_LINE: &str = "l\t10\t1700000100\tlink\t777\talice\tstaff\t1000\t1000\ttarget.mp4\n";

fn attrs_of(entry: &RemoteEntry) -> &EntryAttrs {
    entry.attrs.as_ref().expect("widened line carries attrs")
}

// 'parses permission mode, owner and group from a regular file line'
#[test]
fn parses_permission_mode_owner_and_group_from_a_regular_file_line() {
    let entries = parse_list_output(FILE_LINE);
    let attrs = attrs_of(&entries[0]);
    assert_eq!(attrs.mode.as_deref(), Some("644"));
    assert_eq!(attrs.owner.as_deref(), Some("alice"));
    assert_eq!(attrs.group.as_deref(), Some("staff"));
}

// 'parses permission mode from a directory line'
#[test]
fn parses_permission_mode_from_a_directory_line() {
    let entries = parse_list_output(DIR_LINE);
    assert_eq!(attrs_of(&entries[0]).mode.as_deref(), Some("755"));
}

// 'parses numeric uid and gid when the line carries them'
#[test]
fn parses_numeric_uid_and_gid() {
    let entries = parse_list_output(FILE_LINE);
    assert_eq!(attrs_of(&entries[0]).uid, Some(1000));
    assert_eq!(attrs_of(&entries[0]).gid, Some(1000));
}

// 'surfaces the symlink target on a symlink line'
#[test]
fn surfaces_the_symlink_target_on_a_symlink_line() {
    let entries = parse_list_output(SYMLINK_LINE);
    assert_eq!(attrs_of(&entries[0]).target.as_deref(), Some("target.mp4"));
}

// 'leaves the target null/undefined on a regular file line — never an empty-string artifact'
#[test]
fn leaves_the_target_null_on_a_regular_file_line() {
    let entries = parse_list_output(FILE_LINE);
    assert_eq!(attrs_of(&entries[0]).target, None);
    assert_eq!(serde_json::to_value(&entries[0]).unwrap()["target"], Value::Null);
}

// 'still parses the existing type/size/mtime/name columns'
#[test]
fn still_parses_the_existing_columns_on_a_widened_line() {
    let entries = parse_list_output(FILE_LINE);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "readme.txt");
    assert_eq!(entries[0].entry_type, EntryType::File);
    assert_eq!(entries[0].size, 1024);
    assert_eq!(entries[0].modified, 1_700_000_000_000);
}

// 'skips a truncated line that does not have enough columns to be a valid widened row'
#[test]
fn skips_a_truncated_line() {
    let out = parse_list_output(&format!("f\t1\t1\n{FILE_LINE}"));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "readme.txt");
}

// 'skips a line where the type column is empty'
#[test]
fn skips_a_line_where_the_type_column_is_empty() {
    let out = parse_list_output(&format!("\t1\t1\tok\n{FILE_LINE}"));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].name, "readme.txt");
}

#[test]
fn a_widened_line_with_blank_or_non_numeric_columns_reads_them_as_null() {
    let entries = parse_list_output("f\t1\t1\tx.bin\t\t\t\tabc\t\t\n");
    assert_eq!(
        entries[0].attrs,
        Some(EntryAttrs { mode: None, owner: None, group: None, uid: None, gid: None, target: None })
    );
}

// ---------------------------------------------------------------------------
// remote-list.test.js: readdirEntries — widened attributes
// ---------------------------------------------------------------------------

fn clip() -> DirItem {
    item("clip.mp4", 0o100644, 5_242_880, 1_700_000_000)
}

// 'preserves the permission bits from attrs.mode — not just the dir/file mask'
#[test]
fn readdir_preserves_the_permission_bits() {
    let entries = readdir_entries(&[item("clip.mp4", 0o100644, 0, 0)]);
    assert_eq!(attrs_of(&entries[0]).mode.as_deref(), Some("644"));
}

// 'surfaces uid and gid from the attrs blob'
#[test]
fn readdir_surfaces_uid_and_gid() {
    let entries = readdir_entries(&[clip()]);
    assert_eq!(attrs_of(&entries[0]).uid, Some(1000));
    assert_eq!(attrs_of(&entries[0]).gid, Some(1000));
}

// 'leaves the symlink target null/undefined — readdir has no readlink equivalent'
#[test]
fn readdir_leaves_the_symlink_target_null() {
    let entries = readdir_entries(&[item("link", 0o120777, 0, 0)]);
    assert_eq!(attrs_of(&entries[0]).target, None);
}

// 'still surfaces the existing name/type/size/modified columns'
#[test]
fn readdir_still_surfaces_the_existing_columns() {
    let entries = readdir_entries(&[item("clip.mp4", 0o100644, 12, 1_700_000_000)]);
    assert_eq!(entries[0].name, "clip.mp4");
    assert_eq!(entries[0].entry_type, EntryType::File);
    assert_eq!(entries[0].size, 12);
    assert_eq!(entries[0].modified, 1_700_000_000_000);
}

// 'flags a directory from mode bits the same way as before'
#[test]
fn readdir_flags_a_directory_from_mode_bits() {
    let entries = readdir_entries(&[item("Photos", 0o040755, 4096, 1_700_000_000)]);
    assert_eq!(entries[0].entry_type, EntryType::Dir);
    assert_eq!(entries[0].name, "Photos");
}

#[test]
fn readdir_defaults_missing_attributes() {
    let entries = readdir_entries(&[DirItem { filename: "bare".into(), attrs: FileAttrs::default() }]);
    assert_eq!(
        entries,
        vec![RemoteEntry {
            name: "bare".into(),
            entry_type: EntryType::File,
            size: 0,
            modified: 0,
            attrs: Some(EntryAttrs { mode: Some("0".into()), owner: None, group: None, uid: None, gid: None, target: None }),
        }]
    );
}

// ---------------------------------------------------------------------------
// remote-list.test.js: both listing paths agree on entry shape
// ---------------------------------------------------------------------------

const SHARED_KEYS: [&str; 10] = ["name", "type", "size", "modified", "mode", "owner", "group", "uid", "gid", "target"];

// 'a find-parsed entry exposes every shared key'
#[test]
fn a_find_parsed_entry_exposes_every_shared_key() {
    let entries = parse_list_output(FILE_LINE);
    let found = keys(&entries[0]);
    for key in SHARED_KEYS {
        assert!(found.contains(&key.to_string()), "missing {key}");
    }
}

// 'a readdir-parsed entry exposes every shared key'
#[test]
fn a_readdir_parsed_entry_exposes_every_shared_key() {
    let entries = readdir_entries(&[item("readme.txt", 0o100644, 1024, 1_700_000_000)]);
    let found = keys(&entries[0]);
    for key in SHARED_KEYS {
        assert!(found.contains(&key.to_string()), "missing {key}");
    }
}

// 'a readdir entry has null (not a wrong type) for fields readdir cannot supply'
#[test]
fn a_readdir_entry_has_null_for_fields_readdir_cannot_supply() {
    let json = serde_json::to_value(&readdir_entries(&[item("readme.txt", 0o100644, 1024, 1_700_000_000)])[0]).unwrap();
    assert_eq!(json["owner"], Value::Null);
    assert_eq!(json["group"], Value::Null);
    assert_eq!(json["target"], Value::Null);
}

// 'a find entry exposes owner/group as strings and uid/gid as numbers, both consistent'
#[test]
fn a_find_entry_exposes_owner_group_as_strings_and_uid_gid_as_numbers() {
    let json = serde_json::to_value(&parse_list_output(FILE_LINE)[0]).unwrap();
    assert!(json["owner"].is_string());
    assert!(json["group"].is_string());
    assert!(json["uid"].is_number());
    assert!(json["gid"].is_number());
}

// 'a readdir entry exposes uid/gid as numbers and leaves owner/group as null'
#[test]
fn a_readdir_entry_exposes_uid_gid_as_numbers_and_owner_group_as_null() {
    let json = serde_json::to_value(&readdir_entries(&[item("readme.txt", 0o100644, 1024, 1_700_000_000)])[0]).unwrap();
    assert!(json["uid"].is_number());
    assert!(json["gid"].is_number());
    assert!(json["owner"].is_null());
    assert!(json["group"].is_null());
}

#[test]
fn a_four_column_entry_serialises_without_the_widened_keys() {
    let json = serde_json::to_value(&parse_list_output("f\t1\t1\tok\n")[0]).unwrap();
    assert_eq!(json, serde_json::json!({ "name": "ok", "type": "file", "size": 1, "modified": 1000 }));
}

// ---------------------------------------------------------------------------
// trash-listings.test.js
// ---------------------------------------------------------------------------

// 'the readdir fallback' > 'leaves the trash out of the entries it maps'
#[test]
fn the_readdir_fallback_leaves_the_trash_out() {
    let entries = readdir_entries(&[
        item(".winraid-trash", 0o040755, 4096, 1_700_000_000),
        item("photos", 0o040755, 4096, 1_700_000_000),
        item("notes.txt", 0o100644, 12, 1_700_000_000),
    ]);
    let shapes: Vec<(String, EntryType, u64, i64)> =
        entries.iter().map(|entry| (entry.name.clone(), entry.entry_type, entry.size, entry.modified)).collect();
    assert_eq!(
        shapes,
        vec![
            ("photos".to_string(), EntryType::Dir, 4096, 1_700_000_000_000),
            ("notes.txt".to_string(), EntryType::File, 12, 1_700_000_000_000),
        ]
    );
}

// 'the find listing' > 'lists the connection folder without the trash'
// Runs the real command, so it needs a POSIX shell with GNU find (skipped on
// Windows, where these commands never run: they run on the NAS).
#[cfg(unix)]
#[test]
fn the_find_listing_lists_the_connection_folder_without_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("photos")).unwrap();
    std::fs::write(root.join("photos").join("kept.jpg"), "kept").unwrap();
    std::fs::create_dir_all(root.join(".winraid-trash").join("entry1").join("album")).unwrap();
    std::fs::write(root.join(".winraid-trash").join("entry1").join("album").join("deleted.jpg"), "deleted").unwrap();
    std::fs::write(root.join(".winraid-trash").join("entry1").join("meta.json"), "{}").unwrap();

    let command = list_command(root.to_str().unwrap()).unwrap();
    let output = std::process::Command::new("sh").arg("-c").arg(&command).output().unwrap();
    let listed = parse_list_output(&String::from_utf8(output.stdout).unwrap());
    assert_eq!(names(&listed), ["photos"]);
}

// ---------------------------------------------------------------------------
// Browser ordering (the remote:list handler's sortEntries)
// ---------------------------------------------------------------------------

#[test]
fn names_compare_case_insensitively_with_lowercase_first_on_a_tie() {
    use std::cmp::Ordering::*;
    assert_eq!(compare_names("apple", "Banana"), Less);
    assert_eq!(compare_names("Banana", "apple"), Greater);
    assert_eq!(compare_names("a", "A"), Less);
    assert_eq!(compare_names("A", "b"), Less);
    assert_eq!(compare_names("same", "same"), Equal);
    assert_eq!(compare_names("file10", "file2"), Less);
}

#[test]
fn the_browser_order_drops_dot_names_and_puts_folders_first() {
    let sorted = sort_for_browser(vec![
        plain("zeta.txt", EntryType::File, 1, 0),
        plain(".hidden", EntryType::File, 1, 0),
        plain("Beta", EntryType::Dir, 0, 0),
        plain("alpha.txt", EntryType::File, 1, 0),
        plain(".config", EntryType::Dir, 0, 0),
        plain("alpha", EntryType::Dir, 0, 0),
        plain("Alpha.txt", EntryType::File, 1, 0),
    ]);
    assert_eq!(names(&sorted), ["alpha", "Beta", "alpha.txt", "Alpha.txt", "zeta.txt"]);
}

// ---------------------------------------------------------------------------
// list_directory (the remote:list handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn list_refuses_an_invalid_path_without_touching_the_nas() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran(""));
    for path in ["", "relative/path", "/mnt/user/../etc", "/mnt/user/a\u{0}b"] {
        let error = list_directory(&*nas, path).await.unwrap_err();
        assert_eq!(error.to_string(), "Invalid remote path", "{path:?}");
    }
    assert_eq!(nas.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn list_uses_one_find_and_sorts_for_the_browser() {
    let nas = FakeNas::new();
    nas.dir(MEDIA);
    nas.on_exec(move |_| ran(&format!("{FILE_LINE}{DIR_LINE}")));

    let outcome = list_directory(&*nas, MEDIA).await.unwrap();

    assert_eq!(names(&outcome.entries), ["Documents", "readme.txt"]);
    assert_eq!(outcome.exec_capable, Some(true));
    assert_eq!(nas.commands(), [list_command(MEDIA).unwrap()]);
    assert!(nas.calls_of("readdir").is_empty());
}

#[tokio::test]
async fn list_falls_back_to_readdir_when_find_exits_non_zero() {
    let nas = FakeNas::new();
    nas.dir(&format!("{MEDIA}/photos")).file(&format!("{MEDIA}/notes.txt"), "hello");
    nas.file(&format!("{MEDIA}/.secret"), "x").dir(&format!("{MEDIA}/.winraid-trash/entry1"));
    nas.on_exec(|_| exited(1, "find: unknown predicate `-printf'"));

    let outcome = list_directory(&*nas, MEDIA).await.unwrap();

    assert_eq!(names(&outcome.entries), ["photos", "notes.txt"]);
    assert_eq!(outcome.exec_capable, Some(true));
    assert_eq!(nas.calls_of("readdir"), [format!("readdir {MEDIA}")]);
}

#[tokio::test]
async fn list_falls_back_to_readdir_when_find_prints_nothing() {
    let nas = FakeNas::new();
    nas.file(&format!("{MEDIA}/a.txt"), "a");
    nas.on_exec(|_| ran("  \n"));
    let outcome = list_directory(&*nas, MEDIA).await.unwrap();
    assert_eq!(names(&outcome.entries), ["a.txt"]);
    assert_eq!(outcome.exec_capable, Some(true));
}

#[tokio::test]
async fn list_records_a_refused_exec_channel_and_still_lists() {
    let nas = FakeNas::new();
    nas.file(&format!("{MEDIA}/a.txt"), "a");
    nas.on_exec(|_| Err(exec_refused()));
    let outcome = list_directory(&*nas, MEDIA).await.unwrap();
    assert_eq!(names(&outcome.entries), ["a.txt"]);
    assert_eq!(outcome.exec_capable, Some(false));
}

#[tokio::test]
async fn list_leaves_exec_capability_unknown_without_exec() {
    let nas = FakeNas::new();
    nas.file(&format!("{MEDIA}/a.txt"), "a");
    let outcome = list_directory(&*nas, MEDIA).await.unwrap();
    assert_eq!(names(&outcome.entries), ["a.txt"]);
    assert_eq!(outcome.exec_capable, None);
}

#[tokio::test]
async fn list_fails_with_the_readdir_message_when_the_folder_cannot_be_read() {
    let nas = FakeNas::new();
    let error = list_directory(&*nas, "/mnt/user/missing").await.unwrap_err();
    assert_eq!(error.to_string(), "No such file");

    let locked = FakeNas::new();
    locked.dir(MEDIA).fail(Op::ReadDir, MEDIA, permission_denied());
    assert_eq!(list_directory(&*locked, MEDIA).await.unwrap_err().to_string(), "Permission denied");
}

#[tokio::test]
async fn list_goes_straight_to_readdir_for_a_path_it_cannot_quote() {
    let nas = FakeNas::new();
    let odd = format!("{MEDIA}/a\nb");
    nas.file(&format!("{odd}/inside.txt"), "x");
    nas.on_exec(|_| ran(FILE_LINE));
    let outcome = list_directory(&*nas, &odd).await.unwrap();
    assert_eq!(names(&outcome.entries), ["inside.txt"]);
    assert!(nas.commands().is_empty(), "no command may carry a newline: {:?}", nas.commands());
}

// ---------------------------------------------------------------------------
// list_directory_paged: large folders stream instead of freezing the UI
// ---------------------------------------------------------------------------

const LARGE: usize = 50_000;
const PAGE: usize = 500;
const BATCH: usize = 100;

#[tokio::test]
async fn the_first_page_of_a_huge_folder_arrives_before_the_folder_has_been_read() {
    let nas = FakeNas::new();
    nas.synthetic_dir(MEDIA, LARGE);
    nas.set_read_dir_batch(BATCH);
    let observer = nas.clone();
    let mut served_at_first_page = None;
    let mut sizes = Vec::new();
    let mut seen = HashSet::new();

    let summary = list_directory_paged(&*nas, MEDIA, PAGE, &mut |page: ListPage| {
        if page.index == 0 {
            served_at_first_page = Some(observer.items_served());
        }
        assert_eq!(page.index, sizes.len());
        sizes.push(page.entries.len());
        for entry in page.entries {
            assert!(seen.insert(entry.name), "an entry arrived twice");
        }
        ControlFlow::Continue(())
    })
    .await
    .unwrap();

    let served = served_at_first_page.expect("a first page");
    assert!(served <= PAGE + BATCH, "first page came after {served} entries were pulled");
    assert!(sizes.iter().all(|size| *size <= PAGE && *size > 0));
    assert_eq!(seen.len(), LARGE);
    assert_eq!(summary.total, LARGE);
    assert!(!summary.stopped);
    assert!(!summary.partial);
}

#[tokio::test]
async fn stopping_after_the_first_page_stops_pulling_from_the_nas() {
    let nas = FakeNas::new();
    nas.synthetic_dir(MEDIA, LARGE);
    nas.set_read_dir_batch(BATCH);
    let mut pages = 0;

    let summary = list_directory_paged(&*nas, MEDIA, PAGE, &mut |_page: ListPage| {
        pages += 1;
        ControlFlow::Break(())
    })
    .await
    .unwrap();

    assert_eq!(pages, 1);
    assert!(summary.stopped);
    assert!(nas.items_served() <= PAGE + BATCH, "kept pulling: {} entries", nas.items_served());
}

#[tokio::test]
async fn find_output_is_paged_as_it_streams_in() {
    let nas = FakeNas::new();
    nas.dir(MEDIA);
    nas.set_stream_chunk(4096);
    let output = Arc::new(find_lines(LARGE));
    let total_bytes = output.len();
    let served = output.clone();
    nas.on_exec(move |_| ran(&served));
    let observer = nas.clone();
    let mut streamed_at_first_page = None;
    let mut count = 0;

    let summary = list_directory_paged(&*nas, MEDIA, PAGE, &mut |page: ListPage| {
        if page.index == 0 {
            streamed_at_first_page = Some(observer.bytes_streamed());
        }
        assert!(page.entries.len() <= PAGE);
        count += page.entries.len();
        ControlFlow::Continue(())
    })
    .await
    .unwrap();

    let streamed = streamed_at_first_page.expect("a first page");
    assert!(streamed < total_bytes / 10, "first page came after {streamed} of {total_bytes} bytes");
    assert_eq!(count, LARGE);
    assert_eq!(summary.total, LARGE);
    assert_eq!(summary.exec_capable, Some(true));
    assert!(nas.calls_of("readdir").is_empty());
}

#[tokio::test]
async fn stopping_a_find_listing_closes_the_stream() {
    let nas = FakeNas::new();
    nas.dir(MEDIA);
    let output = Arc::new(find_lines(LARGE));
    let total_bytes = output.len();
    let served = output.clone();
    nas.on_exec(move |_| ran(&served));

    let summary =
        list_directory_paged(&*nas, MEDIA, PAGE, &mut |_page: ListPage| ControlFlow::Break(())).await.unwrap();

    assert!(summary.stopped);
    assert!(nas.bytes_streamed() < total_bytes / 10, "kept streaming: {} bytes", nas.bytes_streamed());
}

#[tokio::test]
async fn a_find_that_fails_after_delivering_entries_is_partial_and_never_repeats() {
    let nas = FakeNas::new();
    nas.synthetic_dir(MEDIA, 10);
    nas.on_exec(|_| {
        let mut output = exited(1, "find: 'x': Permission denied").unwrap();
        output.stdout = find_lines(3);
        Ok(output)
    });
    let collected = Mutex::new(Vec::new());

    let summary = list_directory_paged(&*nas, MEDIA, 2, &mut |page: ListPage| {
        collected.lock().unwrap().extend(page.entries);
        ControlFlow::Continue(())
    })
    .await
    .unwrap();

    assert!(summary.partial);
    assert_eq!(summary.total, 3);
    assert_eq!(collected.lock().unwrap().len(), 3);
    assert!(nas.calls_of("readdir").is_empty(), "no fallback after pages went out");
}

#[tokio::test]
async fn a_find_that_fails_before_any_entry_falls_back_to_batched_readdir() {
    let nas = FakeNas::new();
    nas.synthetic_dir(MEDIA, 1_200);
    nas.on_exec(|_| exited(1, ""));
    let mut sizes = Vec::new();

    let summary = list_directory_paged(&*nas, MEDIA, PAGE, &mut |page: ListPage| {
        sizes.push(page.entries.len());
        ControlFlow::Continue(())
    })
    .await
    .unwrap();

    assert_eq!(sizes, [500, 500, 200]);
    assert_eq!(summary.total, 1_200);
    assert_eq!(summary.exec_capable, Some(true));
    assert!(!summary.partial);
}

#[tokio::test]
async fn an_empty_folder_delivers_no_page() {
    let nas = FakeNas::new();
    nas.dir(MEDIA);
    let mut pages = 0;
    let summary = list_directory_paged(&*nas, MEDIA, PAGE, &mut |_page: ListPage| {
        pages += 1;
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    assert_eq!(pages, 0);
    assert_eq!(summary.total, 0);
}

#[tokio::test]
async fn a_page_size_of_zero_is_treated_as_one() {
    let nas = FakeNas::new();
    nas.file(&format!("{MEDIA}/a"), "1").file(&format!("{MEDIA}/b"), "2").file(&format!("{MEDIA}/c"), "3");
    let mut sizes = Vec::new();
    list_directory_paged(&*nas, MEDIA, 0, &mut |page: ListPage| {
        sizes.push(page.entries.len());
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    assert_eq!(sizes, [1, 1, 1]);
}

#[tokio::test]
async fn pages_never_carry_dot_names_or_the_trash() {
    let nas = FakeNas::new();
    nas.file(&format!("{MEDIA}/a.txt"), "a").file(&format!("{MEDIA}/.hidden"), "h");
    nas.dir(&format!("{MEDIA}/.winraid-trash")).dir(&format!("{MEDIA}/photos"));
    let mut listed = Vec::new();
    list_directory_paged(&*nas, MEDIA, 10, &mut |page: ListPage| {
        listed.extend(names(&page.entries));
        ControlFlow::Continue(())
    })
    .await
    .unwrap();
    listed.sort();
    assert_eq!(listed, ["a.txt", "photos"]);
}

#[tokio::test]
async fn a_paged_listing_refuses_an_invalid_path_and_reports_a_read_failure() {
    let nas = FakeNas::new();
    let error = list_directory_paged(&*nas, "/a/../b", PAGE, &mut |_page: ListPage| ControlFlow::Continue(()))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Invalid remote path");
    assert!(nas.calls().is_empty());

    let error = list_directory_paged(&*nas, "/missing", PAGE, &mut |_page: ListPage| ControlFlow::Continue(()))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "No such file");
    assert!(matches!(error, winraid_lib::remote::RemoteError::Session(ref session) if session.kind == SessionErrorKind::NoSuchFile));
}
