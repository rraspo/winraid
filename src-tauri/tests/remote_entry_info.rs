//! Acceptance tests for one entry's attributes: the commands and parsers
//! (mirroring `electron/remote-entry-info.test.js`) and the
//! `remote:entry-info` handler's outcome.

mod remote_common;

use remote_common::*;
use serde_json::json;
use winraid_lib::remote::entry_info::{
    entry_info, entry_info_command, format_mode, parse_entry_info_output, readlink_command, EntryInfo,
};

// ---------------------------------------------------------------------------
// remote-entry-info.test.js
// ---------------------------------------------------------------------------

// 'entryInfoCommand' > 'stats the path itself without following a symlink'
#[test]
fn entry_info_command_stats_the_path_itself_without_following_a_symlink() {
    let cmd = entry_info_command("/mnt/user/media/clip.mp4").unwrap();
    // GNU stat expands backslash escapes only under --printf; with -c the
    // server prints a literal backslash-t and the parser rejects the line.
    assert!(cmd.contains("stat --printf '%a\\t%U\\t%G\\t%W\\t%F\\n'"), "{cmd}");
    assert!(!cmd.contains("stat -c"), "{cmd}");
    assert!(cmd.contains("'/mnt/user/media/clip.mp4'"));
    assert!(!cmd.contains(" -L"));
}

// 'entryInfoCommand' > 'escapes single quotes in the path'
#[test]
fn entry_info_command_escapes_single_quotes_in_the_path() {
    assert!(entry_info_command("/a'b").unwrap().contains("'/a'\\''b'"));
}

// 'readlinkCommand' > 'reads the immediate target, not the fully resolved one'
#[test]
fn readlink_command_reads_the_immediate_target() {
    let cmd = readlink_command("/mnt/user/media/shortcut").unwrap();
    assert_eq!(cmd, "readlink -- '/mnt/user/media/shortcut'");
    assert!(!cmd.contains("-f"));
}

// 'parseEntryInfoOutput' > 'parses mode/owner/group/type for a regular file'
#[test]
fn parses_mode_owner_group_type_for_a_regular_file() {
    assert_eq!(
        parse_entry_info_output("644\tuser\tusers\t0\tregular file\n"),
        Some(EntryInfo { mode: "644".into(), owner: "user".into(), group: "users".into(), created: None, is_symlink: false })
    );
}

// 'parseEntryInfoOutput' > 'parses a directory'
#[test]
fn parses_a_directory() {
    let info = parse_entry_info_output("755\tuser\tusers\t1700000000\tdirectory\n").unwrap();
    assert!(!info.is_symlink);
    assert_eq!(info.created, Some(1_700_000_000_000));
}

// 'parseEntryInfoOutput' > 'flags a symbolic link'
#[test]
fn flags_a_symbolic_link() {
    assert!(parse_entry_info_output("777\tuser\tusers\t0\tsymbolic link\n").unwrap().is_symlink);
}

// 'parseEntryInfoOutput' > 'treats a birth time of 0 as not reported'
#[test]
fn treats_a_birth_time_of_0_as_not_reported() {
    assert_eq!(parse_entry_info_output("644\tuser\tusers\t0\tregular file\n").unwrap().created, None);
}

// 'parseEntryInfoOutput' > 'returns null for malformed output'
#[test]
fn returns_none_for_malformed_output() {
    assert_eq!(parse_entry_info_output("garbage"), None);
    assert_eq!(parse_entry_info_output(""), None);
}

#[test]
fn fails_closed_on_the_literal_backslash_t_output_a_c_format_produces() {
    assert_eq!(parse_entry_info_output("644\\troot\\troot\\t0\\tregular file\n"), None);
}

// 'formatMode' > 'renders the classic rwx triplet'
#[test]
fn format_mode_renders_the_classic_rwx_triplet() {
    assert_eq!(format_mode("755").as_deref(), Some("rwxr-xr-x"));
    assert_eq!(format_mode("644").as_deref(), Some("rw-r--r--"));
    assert_eq!(format_mode("600").as_deref(), Some("rw-------"));
}

// 'formatMode' > 'uses only the last three digits when a leading special-bits digit is present'
#[test]
fn format_mode_uses_only_the_last_three_digits() {
    assert_eq!(format_mode("0755").as_deref(), Some("rwxr-xr-x"));
}

// 'formatMode' > 'returns null for input that is not an octal mode' (the
// `undefined` case has no Rust counterpart)
#[test]
fn format_mode_returns_none_for_input_that_is_not_an_octal_mode() {
    assert_eq!(format_mode("abc"), None);
    assert_eq!(format_mode(""), None);
}

// ---------------------------------------------------------------------------
// Beyond the vitest suite
// ---------------------------------------------------------------------------

#[test]
fn format_mode_trims_and_refuses_non_octal_digits_and_wrong_lengths() {
    assert_eq!(format_mode(" 750 ").as_deref(), Some("rwxr-x---"));
    assert_eq!(format_mode("4755").as_deref(), Some("rwxr-xr-x"));
    assert_eq!(format_mode("000").as_deref(), Some("---------"));
    for bad in ["789", "75", "07555", "7a5", "-755"] {
        assert_eq!(format_mode(bad), None, "{bad}");
    }
}

#[test]
fn parse_reads_only_the_first_line_and_trims_each_field() {
    let info = parse_entry_info_output(" 640 \t nas \t users \t 1700000000 \t regular file \n755\tx\ty\t0\tdirectory\n").unwrap();
    assert_eq!(info, EntryInfo { mode: "640".into(), owner: "nas".into(), group: "users".into(), created: Some(1_700_000_000_000), is_symlink: false });
    assert_eq!(parse_entry_info_output("644\tuser\tusers\t-\tregular file").unwrap().created, None);
}

#[test]
fn the_commands_refuse_control_characters_and_keep_metacharacters_quoted() {
    assert!(entry_info_command("/a\nb").is_err());
    assert!(readlink_command("/a\u{0}b").is_err());
    for evil in ["/x$(reboot)", "/x`reboot`", "/x';reboot;'"] {
        assert!(!outside_quotes(&entry_info_command(evil).unwrap()).contains("reboot"), "{evil}");
        assert!(!outside_quotes(&readlink_command(evil).unwrap()).contains("reboot"), "{evil}");
    }
}

// ---------------------------------------------------------------------------
// entry_info (the remote:entry-info handler)
// ---------------------------------------------------------------------------

const CLIP: &str = "/mnt/user/media/clip.mp4";
const LINK: &str = "/mnt/user/media/shortcut";

#[tokio::test]
async fn reads_a_regular_file_without_asking_for_a_link_target() {
    let nas = FakeNas::new();
    nas.on_exec(|command| if command.starts_with("stat ") { ran("644\tnas\tusers\t0\tregular file\n") } else { ran("") });

    let details = entry_info(&*nas, CLIP).await.unwrap();

    assert_eq!(nas.commands(), [entry_info_command(CLIP).unwrap()]);
    assert_eq!(details.symlink_target, None);
    assert_eq!(
        serde_json::to_value(&details).unwrap(),
        json!({ "mode": "644", "owner": "nas", "group": "users", "created": null, "isSymlink": false, "symlinkTarget": null })
    );
}

#[tokio::test]
async fn reads_a_symlinks_immediate_target() {
    let nas = FakeNas::new();
    nas.on_exec(|command| {
        if command.starts_with("stat ") {
            ran("777\tnas\tusers\t0\tsymbolic link\n")
        } else {
            ran("  ../videos/clip.mp4  \nsecond line\n")
        }
    });

    let details = entry_info(&*nas, LINK).await.unwrap();

    assert_eq!(nas.commands(), [entry_info_command(LINK).unwrap(), readlink_command(LINK).unwrap()]);
    assert!(details.info.is_symlink);
    assert_eq!(details.symlink_target.as_deref(), Some("../videos/clip.mp4"));
}

#[tokio::test]
async fn an_unreadable_link_target_still_reports_the_rest() {
    let nas = FakeNas::new();
    nas.on_exec(|command| if command.starts_with("stat ") { ran("777\tnas\tusers\t0\tsymbolic link\n") } else { Err(channel_lost("gone")) });
    let details = entry_info(&*nas, LINK).await.unwrap();
    assert!(details.info.is_symlink);
    assert_eq!(details.symlink_target, None);
}

#[tokio::test]
async fn unparseable_stat_output_is_named() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran("stat: cannot stat\n"));
    assert_eq!(entry_info(&*nas, CLIP).await.unwrap_err().to_string(), "Could not read entry attributes");
}

#[tokio::test]
async fn an_exec_failure_carries_its_message() {
    let nas = FakeNas::new();
    nas.on_exec(|_| Err(exec_refused()));
    assert_eq!(entry_info(&*nas, CLIP).await.unwrap_err().to_string(), "exec denied");
}

#[tokio::test]
async fn entry_info_refuses_a_bad_path_without_running_anything() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran("644\tnas\tusers\t0\tregular file\n"));
    for path in ["clip.mp4", "/mnt/../etc/passwd", "/mnt/user/a\nb", ""] {
        assert_eq!(entry_info(&*nas, path).await.unwrap_err().to_string(), "Invalid remote path", "{path:?}");
    }
    assert!(nas.calls().is_empty());
}
