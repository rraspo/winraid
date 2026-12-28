//! Acceptance tests for mirror verification: `remote:verify-clean` (which
//! local files exist on the NAS) and `remote:verify-delete` (removing the
//! local copies the user confirmed). Local folders are real temp dirs; the NAS
//! is the in-memory fake.

mod remote_common;

use std::fs;
use std::path::Path;

use remote_common::*;
use serde_json::json;
use winraid_lib::verify::{verify_clean, verify_delete, VerifyDeleteFailure};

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
    nas.file(&format!("{BASE}/a.txt"), "remote").file(&format!("{BASE}/sub/deep/c.txt"), "remote");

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
async fn a_file_counts_as_confirmed_when_something_exists_at_its_path_whatever_it_holds() {
    // Existence is all that is compared: size and content are not.
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "photo.jpg", "a full-size local photo");
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/photo.jpg"), "x");

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.confirmed, ["photo.jpg"]);
    assert!(report.not_found.is_empty());
}

#[tokio::test]
async fn a_stat_that_fails_for_any_reason_counts_as_not_found() {
    let temp = tempfile::tempdir().unwrap();
    write_local(temp.path(), "locked.txt", "x");
    write_local(temp.path(), "fine.txt", "x");
    let nas = FakeNas::new();
    nas.file(&format!("{BASE}/locked.txt"), "x").file(&format!("{BASE}/fine.txt"), "x");
    nas.fail(Op::Stat, &format!("{BASE}/locked.txt"), permission_denied());

    let report = verify_clean(&*nas, BASE, temp.path()).await.unwrap();

    assert_eq!(report.confirmed, ["fine.txt"]);
    assert_eq!(report.not_found, ["locked.txt"]);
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

    assert_eq!(serde_json::to_value(&report).unwrap(), json!({ "total": 1, "confirmed": ["a.txt"], "notFound": [] }));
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
