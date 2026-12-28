//! Acceptance tests for the watcher's ignore and extension rules. Each test
//! names the JavaScript test it mirrors (`electron/watch-rules.test.js`, and
//! the "ignore rules applied by the watcher" group of
//! `electron/watcher.test.js`).

use std::path::{Path, PathBuf};

use serde_json::json;
use winraid_lib::watcher::{is_extension_blocked, is_ignored_name, is_ignored_path, ExtensionFilter};

fn root() -> PathBuf {
    PathBuf::from(r"C:\Users\user\Videos")
}

fn filter(extensions: &[&str], ignored: &[&str]) -> ExtensionFilter {
    ExtensionFilter {
        extensions: extensions.iter().map(|ext| ext.to_string()).collect(),
        ignored_extensions: ignored.iter().map(|ext| ext.to_string()).collect(),
    }
}

fn blocked(path: &str, extensions: &[&str], ignored: &[&str]) -> bool {
    is_extension_blocked(Path::new(path), &filter(extensions, ignored))
}

// ---------------------------------------------------------------------------
// is_ignored_name (watch-rules.test.js › isIgnoredName)
// ---------------------------------------------------------------------------

// JS: isIgnoredName › ignores dotfiles and dot-folders
#[test]
fn ignores_dotfiles_and_dot_folders() {
    assert!(is_ignored_name(".hidden"));
    assert!(is_ignored_name(".git"));
    assert!(is_ignored_name("."));
}

// JS: isIgnoredName › ignores names ending in .tmp or .part
#[test]
fn ignores_names_ending_in_tmp_or_part() {
    assert!(is_ignored_name("movie.mkv.tmp"));
    assert!(is_ignored_name("movie.mkv.part"));
    assert!(is_ignored_name(".tmp"));
}

// JS: isIgnoredName › keeps ordinary names, including ones that only contain those words
#[test]
fn keeps_ordinary_names_including_ones_that_only_contain_those_words() {
    for name in ["movie.mkv", "a.tmp.mkv", "notes.partial", "tmp", "part", "Season 1"] {
        assert!(!is_ignored_name(name), "{name} must not be ignored");
    }
}

// JS: isIgnoredName › matches the suffixes case-sensitively
// JS: watcher.test.js › ignore rules › matches the suffixes case-sensitively: .TMP and .PART are not ignored
#[test]
fn matches_the_suffixes_case_sensitively() {
    assert!(!is_ignored_name("movie.TMP"));
    assert!(!is_ignored_name("movie.Part"));
}

// ---------------------------------------------------------------------------
// is_ignored_path (watcher.test.js › ignore rules applied by the watcher)
// ---------------------------------------------------------------------------

// JS: ignore rules › ignores dotfiles, .tmp and .part files by their base name
#[test]
fn ignores_dotfiles_tmp_and_part_files_anywhere_in_the_tree() {
    assert!(is_ignored_path(&root(), &root().join(".hidden")));
    assert!(is_ignored_path(&root(), &root().join("movie.mkv.tmp")));
    assert!(is_ignored_path(&root(), &root().join("movie.mkv.part")));
    assert!(is_ignored_path(&root(), &root().join("sub").join(".DS_Store")));
}

// JS: ignore rules › ignores a dot-folder, so nothing under it is watched
#[test]
fn ignores_a_dot_folder_and_everything_under_it() {
    assert!(is_ignored_path(&root(), &root().join(".git")));
    assert!(is_ignored_path(&root(), &root().join(".git").join("HEAD")));
    assert!(is_ignored_path(&root(), &root().join(".git").join("objects").join("ab")));
    assert!(is_ignored_path(&root(), &root().join("partial.part").join("inside.mkv")));
}

// JS: ignore rules › keeps ordinary files and folders, including names with a dot inside
#[test]
fn keeps_ordinary_files_and_folders_including_names_with_a_dot_inside() {
    assert!(!is_ignored_path(&root(), &root().join("movie.mkv")));
    assert!(!is_ignored_path(&root(), &root().join("Season 1")));
    assert!(!is_ignored_path(&root(), &root().join("Season 1").join("e01.mkv")));
    assert!(!is_ignored_path(&root(), &root().join("a.tmp.mkv")));
    assert!(!is_ignored_path(&root(), &root().join("notes.partial")));
}

// JS: ignore rules › matches the suffixes case-sensitively: .TMP and .PART are not ignored
#[test]
fn path_rule_matches_the_suffixes_case_sensitively() {
    assert!(!is_ignored_path(&root(), &root().join("movie.TMP")));
    assert!(!is_ignored_path(&root(), &root().join("movie.Part")));
}

// JS: ignore rules › judges the watched folder itself by the same rule (a dot-named watch folder is ignored)
// Deliberate difference: the port never judges the watch folder's own name,
// so a folder called `.sync` is watched; folders above it are not judged
// either.
#[test]
fn never_judges_the_watch_folder_itself_or_the_folders_above_it() {
    let dot_root = PathBuf::from(r"C:\Users\user\.sync");
    assert!(!is_ignored_path(&dot_root, &dot_root));
    assert!(!is_ignored_path(&dot_root, &dot_root.join("movie.mkv")));
    assert!(is_ignored_path(&dot_root, &dot_root.join(".hidden")));
}

// ---------------------------------------------------------------------------
// ExtensionFilter and is_extension_blocked (watch-rules.test.js › isExtensionBlocked)
// ---------------------------------------------------------------------------

// JS: isExtensionBlocked › blocks nothing when neither list is set or both are empty
#[test]
fn blocks_nothing_when_neither_list_is_set_or_both_are_empty() {
    let none = ExtensionFilter::from_connection(&json!({ "id": "c1" }));
    assert_eq!(none, ExtensionFilter::default());
    assert!(!is_extension_blocked(Path::new(r"C:\Users\user\Videos\a.exe"), &none));
    assert!(!blocked(r"C:\Users\user\Videos\a.exe", &[], &[]));
}

// JS: isExtensionBlocked › treats a non-empty extensions list as an allow list
#[test]
fn treats_a_non_empty_extensions_list_as_an_allow_list() {
    assert!(!blocked(r"C:\Users\user\Videos\a.mkv", &[".mkv", ".mp4"], &[]));
    assert!(blocked(r"C:\Users\user\Videos\a.exe", &[".mkv", ".mp4"], &[]));
}

// JS: isExtensionBlocked › blocks anything in ignoredExtensions
#[test]
fn blocks_anything_in_ignored_extensions() {
    assert!(blocked(r"C:\Users\user\Downloads\a.crdownload", &[], &[".crdownload"]));
    assert!(!blocked(r"C:\Users\user\Downloads\a.mkv", &[], &[".crdownload"]));
}

// JS: isExtensionBlocked › applies ignoredExtensions after the allow list, so it wins
#[test]
fn applies_ignored_extensions_after_the_allow_list_so_it_wins() {
    assert!(blocked(r"C:\Users\user\Videos\a.mkv", &[".mkv"], &[".mkv"]));
}

// JS: isExtensionBlocked › lower-cases the file extension but compares the lists as stored
#[test]
fn lower_cases_the_file_extension_but_compares_the_lists_as_stored() {
    assert!(!blocked(r"C:\Users\user\Videos\A.MKV", &[".mkv"], &[]));
    assert!(blocked(r"C:\Users\user\Videos\a.mkv", &[".MKV"], &[]));
}

// JS: isExtensionBlocked › uses only the last extension
#[test]
fn uses_only_the_last_extension() {
    assert!(blocked(r"C:\Users\user\Videos\a.tar.gz", &[".tar.gz"], &[]));
    assert!(!blocked(r"C:\Users\user\Videos\a.tar.gz", &[".gz"], &[]));
}

// JS: isExtensionBlocked › gives a file with no extension the empty extension: blocked by any allow list unless it lists ""
#[test]
fn gives_a_file_with_no_extension_the_empty_extension() {
    assert!(blocked(r"C:\Users\user\Videos\README", &[".mkv"], &[]));
    assert!(!blocked(r"C:\Users\user\Videos\README", &[""], &[]));
    assert!(!blocked(r"C:\Users\user\Videos\README", &[], &[".mkv"]));
}

// Node's extname: a leading dot is part of the name, not an extension.
#[test]
fn a_dotfile_has_the_empty_extension() {
    assert!(!blocked(r"C:\Users\user\Videos\.bashrc", &[""], &[]));
    assert!(blocked(r"C:\Users\user\Videos\.bashrc", &[".bashrc"], &[]));
}

// The filter reads the connection record as main.js reads `conn.extensions`.
#[test]
fn extension_filter_reads_the_connection_record() {
    let read = ExtensionFilter::from_connection(&json!({
        "id": "c1",
        "extensions": [".mkv", 7, ".mp4"],
        "ignoredExtensions": null
    }));
    assert_eq!(read, filter(&[".mkv", ".mp4"], &[]));

    let both = ExtensionFilter::from_connection(&json!({
        "extensions": [], "ignoredExtensions": [".part"]
    }));
    assert_eq!(both, filter(&[], &[".part"]));
}
