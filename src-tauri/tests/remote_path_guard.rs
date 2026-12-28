//! Acceptance tests for the local path guard (`is_within_base`, mirroring
//! `electron/path-guard.test.js`, plus the traversal, separator, NUL, length
//! and Unicode cases a security boundary needs), the single-segment check
//! remote names pass before they touch a local path, and the remote path
//! shaping the handlers do inline.

use std::path::{Path, PathBuf, MAIN_SEPARATOR};

use serde_json::json;
use winraid_lib::remote::path_guard::{is_safe_local_segment, is_within_base};
use winraid_lib::remote::paths::{
    base_name, checkout_target, classify_move, join_remote, parent_dir, trim_trailing_slashes, MoveActivity,
};

// Built from a platform root rather than literals so the expectations hold on
// Windows (drive letters) and POSIX alike, as the vitest suite does with
// resolve()/join().
fn root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from("C:\\")
    } else {
        PathBuf::from("/")
    }
}

fn abs(parts: &[&str]) -> PathBuf {
    let mut path = root();
    for part in parts {
        path.push(part);
    }
    path
}

fn base() -> PathBuf {
    abs(&["srv", "watched"])
}

fn under(base: &Path, parts: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    for part in parts {
        path.push(part);
    }
    path
}

// ---------------------------------------------------------------------------
// isWithinBase parity
// ---------------------------------------------------------------------------

// 'accepts a direct child and a nested descendant'
#[test]
fn accepts_a_direct_child_and_a_nested_descendant() {
    assert!(is_within_base(&base(), &under(&base(), &["clip.mp4"])));
    assert!(is_within_base(&base(), &under(&base(), &["a", "b", "clip.mp4"])));
}

// 'rejects a traversal that climbs out of the base'
#[test]
fn rejects_a_traversal_that_climbs_out_of_the_base() {
    assert!(!is_within_base(&base(), &under(&base(), &["..", "escape.txt"])));
    assert!(!is_within_base(&base(), &under(&base(), &["a", "..", "..", "escape.txt"])));
}

// 'rejects an unrelated absolute path'
#[test]
fn rejects_an_unrelated_absolute_path() {
    assert!(!is_within_base(&base(), &abs(&["etc", "passwd"])));
}

// 'rejects a sibling whose name merely starts with the base'
#[test]
fn rejects_a_sibling_whose_name_merely_starts_with_the_base() {
    assert!(!is_within_base(&base(), &abs(&["srv", "watched-evil", "loot.txt"])));
    assert!(!is_within_base(&base(), &abs(&["srv", "watchedevil"])));
}

// 'rejects the base itself — callers guard a location to put files in, not the folder'
#[test]
fn rejects_the_base_itself() {
    assert!(!is_within_base(&base(), &base()));
}

// 'normalises the base, so a trailing separator does not change the answer'
#[test]
fn normalises_the_base_so_a_trailing_separator_does_not_change_the_answer() {
    let with_separator = PathBuf::from(format!("{}{}", base().display(), MAIN_SEPARATOR));
    assert!(is_within_base(&with_separator, &under(&base(), &["clip.mp4"])));
}

// 'normalises an unresolved candidate before comparing'
#[test]
fn normalises_an_unresolved_candidate_before_comparing() {
    assert!(is_within_base(&base(), &under(&base(), &[".", "a", "..", "clip.mp4"])));
}

// 'admits nothing when the base is a filesystem root'
#[test]
fn admits_nothing_when_the_base_is_a_filesystem_root() {
    assert!(!is_within_base(&root(), &abs(&["anything"])));
}

// 'the shapes the callers pass' > 'queue:enqueue-batch — a relPath split on forward slashes'
#[test]
fn caller_shape_queue_enqueue_batch() {
    let rel: Vec<&str> = "season 1/ep01.mkv".split('/').collect();
    assert!(is_within_base(&base(), &under(&base(), &rel)));
    let evil: Vec<&str> = "../../etc/passwd".split('/').collect();
    assert!(!is_within_base(&base(), &under(&base(), &evil)));
}

// 'the shapes the callers pass' > 'remote:verify-delete — an already-resolved base joined with a relative name'
#[test]
fn caller_shape_remote_verify_delete() {
    let resolved = base();
    assert!(is_within_base(&resolved, &under(&resolved, &["clip.mp4"])));
    assert!(!is_within_base(&resolved, &under(&resolved, &["..", "clip.mp4"])));
}

// 'the shapes the callers pass' > 'backup:run — a destination joined with the remote relative path'
#[test]
fn caller_shape_backup_run() {
    let local_dest = abs(&["backups", "nas"]);
    let rel: Vec<&str> = "photos/2026/img.jpg".split('/').filter(|part| !part.is_empty()).collect();
    assert!(is_within_base(&local_dest, &under(&local_dest, &rel)));
    let evil: Vec<&str> = "../escape/img.jpg".split('/').collect();
    assert!(!is_within_base(&local_dest, &under(&local_dest, &evil)));
}

// 'rejects malformed input instead of throwing' (null/undefined have no Rust
// counterpart: the signature only takes paths)
#[test]
fn rejects_malformed_input_instead_of_throwing() {
    assert!(!is_within_base(&base(), Path::new("")));
    assert!(!is_within_base(Path::new(""), &under(&base(), &["a.txt"])));
    assert!(!is_within_base(Path::new(""), Path::new("")));
}

// ---------------------------------------------------------------------------
// isWithinBase: unhappy paths beyond the vitest suite
// ---------------------------------------------------------------------------

#[test]
fn rejects_a_very_deep_traversal_chain() {
    let mut parts = vec!["a"];
    parts.extend(std::iter::repeat_n("..", 10_000));
    parts.push("escape.txt");
    assert!(!is_within_base(&base(), &under(&base(), &parts)));
}

#[test]
fn a_traversal_that_climbs_out_and_back_in_is_still_inside() {
    assert!(is_within_base(&base(), &under(&base(), &["..", "watched", "clip.mp4"])));
    assert!(!is_within_base(&base(), &under(&base(), &["..", "watched-evil", "clip.mp4"])));
}

#[test]
fn accepts_a_very_long_name_and_a_very_deep_descendant() {
    let long_name = "x".repeat(10_000);
    assert!(is_within_base(&base(), &under(&base(), &[&long_name])));
    let deep: Vec<&str> = std::iter::repeat_n("d", 1_000).collect();
    assert!(is_within_base(&base(), &under(&base(), &deep)));
}

#[test]
fn rejects_any_path_holding_a_nul() {
    assert!(!is_within_base(&base(), &under(&base(), &["a\u{0}b.txt"])));
    assert!(!is_within_base(&base(), &under(&base(), &["clip.mp4\u{0}"])));
    let base_with_nul = abs(&["srv", "watched\u{0}"]);
    assert!(!is_within_base(&base_with_nul, &under(&base_with_nul, &["clip.mp4"])));
}

#[test]
fn accepts_unicode_names_inside_the_base() {
    assert!(is_within_base(&base(), &under(&base(), &["фото", "日本語 ✓.jpg"])));
    let unicode_base = abs(&["srv", "médias"]);
    assert!(is_within_base(&unicode_base, &under(&unicode_base, &["été.mp4"])));
}

#[test]
fn rejects_unicode_lookalike_siblings() {
    // A hyphen lookalike and a full-width solidus are ordinary characters,
    // so these name siblings of the base, not children.
    assert!(!is_within_base(&base(), &abs(&["srv", "watched\u{2010}evil", "loot.txt"])));
    assert!(!is_within_base(&base(), &abs(&["srv", "watched\u{ff0f}loot.txt"])));
}

#[test]
fn fails_closed_on_a_differently_normalised_spelling_of_the_base() {
    let composed = abs(&["srv", "caf\u{e9}"]);
    let decomposed_child = abs(&["srv", "cafe\u{301}", "clip.mp4"]);
    assert!(!is_within_base(&composed, &decomposed_child));
}

#[test]
fn names_with_quotes_and_shell_metacharacters_are_ordinary_children() {
    assert!(is_within_base(&base(), &under(&base(), &["it's $(x) `y`; z.mp4"])));
}

#[test]
fn resolves_a_relative_candidate_against_the_current_directory() {
    let current = std::env::current_dir().expect("current dir");
    assert!(is_within_base(&current, Path::new("a/b.txt")));
    assert!(!is_within_base(&current, Path::new("../outside.txt")));
}

#[cfg(windows)]
#[test]
fn either_separator_climbs_out_on_windows() {
    assert!(!is_within_base(&base(), &base().join("a/../../escape.txt")));
    assert!(!is_within_base(&base(), &base().join("a\\..\\..\\escape.txt")));
    assert!(!is_within_base(&base(), &base().join("a/..\\../escape.txt")));
    assert!(is_within_base(&base(), &base().join("a/b\\clip.mp4")));
}

#[cfg(windows)]
#[test]
fn another_drive_or_a_unc_share_is_outside_on_windows() {
    assert!(!is_within_base(&base(), Path::new("D:\\srv\\watched\\clip.mp4")));
    assert!(!is_within_base(&base(), Path::new("\\\\nas.local\\media\\clip.mp4")));
}

#[cfg(unix)]
#[test]
fn a_backslash_is_an_ordinary_character_on_posix() {
    assert!(is_within_base(&base(), &under(&base(), &["a\\..\\..\\escape.txt"])));
}

// ---------------------------------------------------------------------------
// is_safe_local_segment
// ---------------------------------------------------------------------------

#[test]
fn a_safe_local_segment_accepts_ordinary_names() {
    for name in ["clip.mp4", "season 1", ".hidden", "..hidden", "it's $(x)", "日本語.jpg", "a".repeat(255).as_str()] {
        assert!(is_safe_local_segment(name), "{name:?} should be accepted");
    }
}

#[test]
fn a_safe_local_segment_refuses_names_that_could_leave_their_folder() {
    let too_long = "a".repeat(256);
    for name in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "..\\..\\evil",
        "../evil",
        "C:evil",
        "a:b",
        "a\u{0}b",
        "a\nb",
        "a\rb",
        "a\tb",
        "a\u{1b}b",
        "a\u{7f}b",
        too_long.as_str(),
    ] {
        assert!(!is_safe_local_segment(name), "{name:?} should be refused");
    }
}

// ---------------------------------------------------------------------------
// Remote path shaping (inline in the electron/main.js handlers)
// ---------------------------------------------------------------------------

#[test]
fn trims_trailing_slashes_down_to_the_root() {
    assert_eq!(trim_trailing_slashes("/mnt/user/media/"), "/mnt/user/media");
    assert_eq!(trim_trailing_slashes("/mnt/user/media//"), "/mnt/user/media");
    assert_eq!(trim_trailing_slashes("/mnt/user/media"), "/mnt/user/media");
    assert_eq!(trim_trailing_slashes("/"), "/");
    assert_eq!(trim_trailing_slashes("///"), "/");
    assert_eq!(trim_trailing_slashes(""), "/");
}

#[test]
fn parent_dir_matches_the_activity_payload_rule() {
    assert_eq!(parent_dir("/a"), "/");
    assert_eq!(parent_dir("/a/b"), "/a");
    assert_eq!(parent_dir("/a/b/"), "/a/b");
    assert_eq!(parent_dir("/"), "/");
    assert_eq!(parent_dir("/mnt/user/media/photos/a.jpg"), "/mnt/user/media/photos");
}

#[test]
fn base_name_is_the_last_segment() {
    assert_eq!(base_name("/a/b.jpg"), "b.jpg");
    assert_eq!(base_name("/a/"), "");
    assert_eq!(base_name("/"), "");
    assert_eq!(base_name("/mnt/user/media/it's.jpg"), "it's.jpg");
}

#[test]
fn join_remote_puts_exactly_one_slash_between() {
    assert_eq!(join_remote("/", "x"), "/x");
    assert_eq!(join_remote("/a", "x"), "/a/x");
    assert_eq!(join_remote("/a/", "x"), "/a/x");
}

#[test]
fn checkout_target_maps_a_remote_folder_under_the_local_root() {
    let local = abs(&["Users", "someone", "Atlas"]);
    assert_eq!(
        checkout_target("/mnt/user/media", "/mnt/user/media/photos/2024", &local),
        Some(under(&local, &["photos", "2024"]))
    );
    assert_eq!(
        checkout_target("/mnt/user/media/", "/mnt/user/media/photos", &local),
        Some(under(&local, &["photos"]))
    );
    assert_eq!(checkout_target("/mnt/user/media", "/mnt/user/media", &local), Some(local.clone()));
    assert_eq!(
        checkout_target("/mnt/user/media", "/srv/other/x", &local),
        Some(under(&local, &["srv", "other", "x"]))
    );
}

#[test]
fn checkout_target_refuses_a_remote_name_that_would_leave_the_local_root() {
    let local = abs(&["Users", "someone", "Atlas"]);
    assert_eq!(checkout_target("/mnt/user/media", "/mnt/user/media/a\\..\\..\\evil", &local), None);
    assert_eq!(checkout_target("/mnt/user/media", "/mnt/user/media/C:evil", &local), None);
    assert_eq!(checkout_target("/mnt/user/media", "/mnt/user/media/ok/a:b", &local), None);
}

#[test]
fn a_move_within_one_folder_is_a_rename() {
    let activity = classify_move("/mnt/user/media/a.jpg", "/mnt/user/media/b.jpg");
    assert_eq!(
        activity,
        MoveActivity::Rename { old_name: "a.jpg".into(), new_name: "b.jpg".into(), dir: "/mnt/user/media".into() }
    );
    assert_eq!(
        serde_json::to_value(&activity).unwrap(),
        json!({ "oldName": "a.jpg", "newName": "b.jpg", "dir": "/mnt/user/media" })
    );
    assert_eq!(
        classify_move("/a.jpg", "/b.jpg"),
        MoveActivity::Rename { old_name: "a.jpg".into(), new_name: "b.jpg".into(), dir: "/".into() }
    );
}

#[test]
fn a_move_across_folders_is_a_move() {
    let activity = classify_move("/mnt/user/media/photos/a.jpg", "/mnt/user/media/archive/a.jpg");
    assert_eq!(
        serde_json::to_value(&activity).unwrap(),
        json!({ "name": "a.jpg", "srcDir": "/mnt/user/media/photos", "dstDir": "/mnt/user/media/archive" })
    );
}
