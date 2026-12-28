//! Acceptance tests for mirror verification: `remote:verify-clean` (which
//! local files exist on the NAS) and `remote:verify-delete` (removing the
//! local copies the user confirmed). Local folders are real temp dirs; the NAS
//! is the in-memory fake.

mod remote_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use remote_common::*;
use serde_json::json;
use winraid_lib::transfer::local_delete::LocalTrash;
use winraid_lib::verify::{verify_clean, verify_delete_with, UnverifiedFile, VerifyDeleteFailure};

const BASE: &str = "/mnt/user/media/Backup";

fn write_local(folder: &Path, relative: &str, content: &str) {
    let path = folder.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

fn text(path: &Path) -> &str {
    path.to_str().expect("temp paths are UTF-8")
}

/// A Recycle Bin that removes the file and remembers it, so the real bin is
/// never filled by the test run. `refuse` makes it refuse every file.
#[derive(Default)]
struct FakeBin {
    refuse: bool,
    trashed: Mutex<Vec<PathBuf>>,
}

impl LocalTrash for FakeBin {
    fn trash(&self, path: &Path) -> Result<(), String> {
        if self.refuse {
            return Err("the Recycle Bin refused the file".to_string());
        }
        fs::remove_file(path).map_err(|error| error.to_string())?;
        self.trashed.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
}

fn verify_delete(folder: &str, rel_paths: &[String]) -> Result<winraid_lib::verify::VerifyDeleteReport, String> {
    verify_delete_with(&FakeBin::default(), folder, rel_paths)
}

// ---------------------------------------------------------------------------
// remote:verify-clean
// ---------------------------------------------------------------------------

#[tokio::test]
async fn splits_the_local_files_into_those_on_the_nas_and_those_not() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["a.txt", "sub/b.txt", "sub/deep/c.txt", ".hidden"] {
        write_local(temp.path(), file, "local");
    }
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/a.txt"), "local").file(&format!("{BASE}/sub/deep/c.txt"), "local");

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.total, 4);
    assert_eq!(sorted(report.confirmed.clone()), ["a.txt", "sub/deep/c.txt"]);
    assert_eq!(sorted(report.not_found.clone()), [".hidden", "sub/b.txt"]);
}

#[tokio::test]
async fn asks_the_nas_once_per_file_and_nothing_else() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["a.txt", "sub/b.txt", "sub/deep/c.txt"] {
        write_local(temp.path(), file, "local");
    }
    let nas = FakeNas::new();
    nas.dir(BASE);

    verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(
        sorted(nas.calls()),
        [format!("stat {BASE}/a.txt"), format!("stat {BASE}/sub/b.txt"), format!("stat {BASE}/sub/deep/c.txt")]
    );
}

#[tokio::test]
async fn folders_themselves_are_not_reported() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("empty").join("nested")).unwrap();
    write_local(temp.path(), "only.txt", "x");
    let nas = FakeNas::new();

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.total, 1);
    assert_eq!(report.not_found, ["only.txt"]);
    assert_eq!(nas.calls().len(), 1);
}

#[tokio::test]
async fn a_file_is_confirmed_only_when_the_remote_size_equals_the_local_size() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "photo.jpg", "a full-size local photo");
    write_local(temp.path(), "empty-upload.mkv", "the whole video");
    write_local(temp.path(), "partial.bin", "0123456789");
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/photo.jpg"), "a full-size local photo")
        .file(&format!("{BASE}/empty-upload.mkv"), "")
        .file(&format!("{BASE}/partial.bin"), "0123");

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.confirmed, ["photo.jpg"]);
    assert_eq!(sorted(report.mismatched.clone()), ["empty-upload.mkv", "partial.bin"]);
    assert!(report.not_found.is_empty() && report.unverified.is_empty());
}

#[tokio::test]
async fn a_remote_folder_where_a_file_belongs_is_mismatched() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");
    let nas = FakeNas::new();
    nas.dir(&format!("{BASE}/a.txt"));

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.mismatched, ["a.txt"]);
    assert!(report.confirmed.is_empty());
}

#[tokio::test]
async fn only_a_missing_file_is_not_found_any_other_stat_failure_is_unverified() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["locked.txt", "fine.txt", "gone.txt", "dropped.txt"] {
        write_local(temp.path(), file, "x");
    }
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/locked.txt"), "x").file(&format!("{BASE}/fine.txt"), "x").file(&format!("{BASE}/dropped.txt"), "x");
    nas.fail(Op::Stat, &format!("{BASE}/locked.txt"), permission_denied());
    nas.fail(Op::Stat, &format!("{BASE}/dropped.txt"), channel_lost("connection reset"));

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.confirmed, ["fine.txt"]);
    assert_eq!(report.not_found, ["gone.txt"]);
    assert_eq!(
        report.unverified,
        [
            UnverifiedFile { file: "dropped.txt".into(), error: "connection reset".into() },
            UnverifiedFile { file: "locked.txt".into(), error: "Permission denied".into() },
        ]
    );
    assert!(report.mismatched.is_empty());
    assert_eq!(report.total, 4);
}

#[tokio::test]
async fn the_connection_root_may_have_trailing_slashes_or_be_the_filesystem_root() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");

    for (base, asked) in [("/mnt/user/media/", "/mnt/user/media/a.txt"), ("/mnt/user//", "/mnt/user/a.txt"), ("/", "/a.txt"), ("", "/a.txt")]
    {
        let nas = FakeNas::new();
        verify_clean(&*nas, base, temp.path()).await.unwrap();
        assert_eq!(nas.calls(), [format!("stat {asked}")], "base {base:?}");
    }
}

#[tokio::test]
async fn names_with_spaces_and_accents_reach_the_nas_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "mis fotos/\u{f1}and\u{fa} 1.jpg", "x");
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/mis fotos/\u{f1}and\u{fa} 1.jpg"), "x");

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.confirmed, ["mis fotos/\u{f1}and\u{fa} 1.jpg"]);
}

#[tokio::test]
async fn an_empty_local_folder_has_nothing_to_check() {
    let temp = tempfile::tempdir().unwrap();
    let nas = FakeNas::new();

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!((report.total, report.confirmed.len(), report.not_found.len()), (0, 0, 0));
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn a_local_folder_that_cannot_be_read_fails_before_the_nas_is_touched() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a_file.txt", "x");
    let nas = FakeNas::new();

    for folder in [temp.path().join("not-there"), temp.path().join("a_file.txt")] {
        let error = verify_clean(&*nas, BASE, &folder).await.unwrap_err();
        assert!(error.starts_with("Cannot read local folder: "), "{error}");
        assert!(error.len() > "Cannot read local folder: ".len(), "the reason is missing: {error}");
    }
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn the_report_serialises_to_the_object_the_dialog_reads() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/a.txt"), "x");

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(
        serde_json::to_value(&report).unwrap(),
        json!({ "total": 1, "confirmed": ["a.txt"], "notFound": [], "mismatched": [], "unverified": [] })
    );
}

// ---------------------------------------------------------------------------
// remote:verify-delete
// ---------------------------------------------------------------------------

fn failure_for(file: &str, report: &winraid_lib::verify::VerifyDeleteReport) -> Option<VerifyDeleteFailure> {
    report.errors.iter().find(|failure| failure.file == file).cloned()
}

#[test]
fn deletes_the_listed_files_and_only_those() {
    let temp = tempfile::tempdir().unwrap();
    for file in ["a.txt", "sub/b.txt", "keep.txt", "sub/keep.txt"] {
        write_local(temp.path(), file, "x");
    }

    let report = verify_delete(text(temp.path()), &["a.txt".to_string(), "sub/b.txt".to_string()]).unwrap();

    assert_eq!(report.deleted, 2);
    assert!(report.errors.is_empty());
    assert!(!temp.path().join("a.txt").exists());
    assert!(!temp.path().join("sub").join("b.txt").exists());
    assert!(temp.path().join("keep.txt").exists());
    assert!(temp.path().join("sub").join("keep.txt").exists());
    assert!(temp.path().join("sub").is_dir(), "folders stay");
}

#[test]
fn the_report_serialises_to_the_object_the_dialog_reads_after_deleting() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");

    let report = verify_delete(text(temp.path()), &["a.txt".to_string(), "gone.txt".to_string()]).unwrap();
    let value = serde_json::to_value(&report).unwrap();

    assert_eq!(value["deleted"], json!(1));
    assert_eq!(value["errors"].as_array().unwrap().len(), 1);
    assert_eq!(value["errors"][0]["file"], json!("gone.txt"));
    assert!(value["errors"][0]["error"].as_str().is_some_and(|reason| !reason.is_empty()));
}

#[test]
fn nothing_to_delete_is_a_successful_empty_report() {
    let temp = tempfile::tempdir().unwrap();
    let report = verify_delete(text(temp.path()), &[]).unwrap();
    assert_eq!((report.deleted, report.errors.len()), (0, 0));
}

#[test]
fn no_folder_is_refused() {
    assert_eq!(verify_delete("", &["a.txt".to_string()]).unwrap_err(), "No local folder specified.");
}

#[test]
fn a_filesystem_root_is_refused_and_nothing_is_deleted() {
    // The names do not exist: a wrongly accepted root would only error per file.
    let rel_paths = ["winraid-acceptance-test-no-such-file.tmp".to_string()];

    assert_eq!(verify_delete("/", &rel_paths).unwrap_err(), "Refusing to delete from a drive root.");
}

#[cfg(windows)]
#[test]
fn a_drive_root_is_refused_in_every_spelling() {
    let rel_paths = ["winraid-acceptance-test-no-such-file.tmp".to_string()];

    for root in ["C:\\", "D:/", "c:\\"] {
        assert_eq!(verify_delete(root, &rel_paths).unwrap_err(), "Refusing to delete from a drive root.", "{root}");
    }
}

#[test]
fn a_path_that_climbs_out_of_the_folder_is_blocked_and_the_file_outside_survives() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("watched");
    write_local(&folder, "sub/inside.txt", "x");
    write_local(temp.path(), "outside.txt", "precious");

    let report = verify_delete(
        text(&folder),
        &["../outside.txt".to_string(), "sub/../../outside.txt".to_string(), "sub/inside.txt".to_string()],
    )
    .unwrap();

    assert_eq!(report.deleted, 1);
    assert_eq!(
        report.errors,
        [
            VerifyDeleteFailure { file: "../outside.txt".into(), error: "Path traversal blocked.".into() },
            VerifyDeleteFailure { file: "sub/../../outside.txt".into(), error: "Path traversal blocked.".into() },
        ]
    );
    assert_eq!(fs::read_to_string(temp.path().join("outside.txt")).unwrap(), "precious");
}

#[test]
fn a_path_that_wanders_but_stays_inside_is_that_file() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "keep.txt", "x");

    let report = verify_delete(text(temp.path()), &["sub/../keep.txt".to_string()]).unwrap();

    assert_eq!(report.deleted, 1);
    assert!(!temp.path().join("keep.txt").exists());
}

#[test]
fn the_folder_itself_is_never_a_target() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");

    for rel in ["", ".", "sub/.."] {
        let report = verify_delete(text(temp.path()), &[rel.to_string()]).unwrap();
        assert_eq!(report.deleted, 0, "{rel:?}");
        assert_eq!(failure_for(rel, &report).map(|failure| failure.error), Some("Path traversal blocked.".to_string()), "{rel:?}");
    }
    assert!(temp.path().exists() && temp.path().join("a.txt").exists());
}

#[test]
fn an_absolute_path_never_reaches_a_file_outside_the_folder() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("watched");
    fs::create_dir_all(&folder).unwrap();
    write_local(temp.path(), "outside.txt", "precious");
    let outside = text(&temp.path().join("outside.txt")).to_string();

    let report = verify_delete(text(&folder), std::slice::from_ref(&outside)).unwrap();

    assert_eq!(report.deleted, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].file, outside);
    assert_eq!(fs::read_to_string(temp.path().join("outside.txt")).unwrap(), "precious");
}

#[test]
fn a_folder_in_the_list_is_not_removed() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "sub/a.txt", "x");

    let report = verify_delete(text(temp.path()), &["sub".to_string()]).unwrap();

    assert_eq!(report.deleted, 0);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].file, "sub");
    assert!(temp.path().join("sub").join("a.txt").exists());
}

#[test]
fn a_missing_file_is_an_error_entry_and_the_rest_carry_on_in_order() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "one.txt", "x");
    write_local(temp.path(), "three.txt", "x");

    let report = verify_delete(
        text(temp.path()),
        &["one.txt".to_string(), "two.txt".to_string(), "three.txt".to_string(), "one.txt".to_string()],
    )
    .unwrap();

    assert_eq!(report.deleted, 2);
    let failed: Vec<&str> = report.errors.iter().map(|failure| failure.file.as_str()).collect();
    assert_eq!(failed, ["two.txt", "one.txt"], "the second `one.txt` is already gone");
    assert!(report.errors.iter().all(|failure| !failure.error.is_empty()));
    assert!(!temp.path().join("three.txt").exists());
}

#[test]
fn the_files_go_to_the_recycle_bin_not_straight_off_the_disk() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "x");
    write_local(temp.path(), "sub/b.txt", "x");
    let bin = FakeBin::default();

    let report = verify_delete_with(&bin, text(temp.path()), &["a.txt".to_string(), "sub/b.txt".to_string()]).unwrap();

    assert_eq!(report.deleted, 2);
    let trashed = bin.trashed.lock().unwrap().clone();
    assert_eq!(trashed, [temp.path().join("a.txt"), temp.path().join("sub").join("b.txt")]);
}

#[test]
fn a_recycle_bin_that_refuses_leaves_the_file_in_place_and_says_why() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "a.txt", "precious");
    let bin = FakeBin { refuse: true, ..FakeBin::default() };

    let report = verify_delete_with(&bin, text(temp.path()), &["a.txt".to_string()]).unwrap();

    assert_eq!(report.deleted, 0);
    assert_eq!(
        report.errors,
        [VerifyDeleteFailure { file: "a.txt".into(), error: "the Recycle Bin refused the file".into() }]
    );
    assert_eq!(fs::read_to_string(temp.path().join("a.txt")).unwrap(), "precious");
}

#[test]
fn a_folder_is_never_handed_to_the_recycle_bin() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "sub/a.txt", "x");
    let bin = FakeBin::default();

    let report = verify_delete_with(&bin, text(temp.path()), &["sub".to_string()]).unwrap();

    assert_eq!(report.deleted, 0);
    assert!(bin.trashed.lock().unwrap().is_empty());
    assert!(temp.path().join("sub").join("a.txt").exists());
}
