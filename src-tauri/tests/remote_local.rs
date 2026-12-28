//! Acceptance tests for the local-file helpers: the recoverable delete,
//! mirroring `electron/local-delete.test.js` (a recording recycle bin stands
//! in for `shell.trashItem`, the outright delete is real), and the
//! `local:clear-folder`, `local:exists` and `local:stat` handlers, including
//! the home-folder containment `local:clear-folder` enforces.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use winraid_lib::remote::local::{
    clear_local_folder, delete_local_file, local_exists, local_stat, LocalDeleteOutcome, LocalOutcome, RecycleBin,
};

struct RecordingBin {
    refusal: Option<String>,
    calls: Mutex<Vec<PathBuf>>,
}

impl RecordingBin {
    fn accepting() -> RecordingBin {
        RecordingBin { refusal: None, calls: Mutex::new(Vec::new()) }
    }

    fn refusing(reason: &str) -> RecordingBin {
        RecordingBin { refusal: Some(reason.into()), calls: Mutex::new(Vec::new()) }
    }

    fn calls(&self) -> Vec<PathBuf> {
        self.calls.lock().unwrap().clone()
    }
}

impl RecycleBin for RecordingBin {
    fn recycle(&self, path: &Path) -> Result<(), String> {
        self.calls.lock().unwrap().push(path.to_path_buf());
        match &self.refusal {
            Some(reason) => Err(reason.clone()),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// local-delete.test.js
// ---------------------------------------------------------------------------

// 'sends it to the recycle bin'
#[test]
fn sends_it_to_the_recycle_bin() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.jpg");
    std::fs::write(&photo, "jpeg").unwrap();
    let bin = RecordingBin::accepting();

    let result = delete_local_file(&bin, &photo);

    assert_eq!(bin.calls(), vec![photo.clone()]);
    assert!(photo.exists(), "nothing but the bin may touch the file");
    assert_eq!(result, LocalDeleteOutcome { ok: true, recycled: Some(true), reason: None, error: None });
    assert_eq!(serde_json::to_value(&result).unwrap(), json!({ "ok": true, "recycled": true }));
}

// 'deletes it outright when there is no recycle bin to take it'
#[test]
fn deletes_it_outright_when_there_is_no_recycle_bin_to_take_it() {
    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.jpg");
    std::fs::write(&photo, "jpeg").unwrap();
    let bin = RecordingBin::refusing("not supported on this volume");

    let result = delete_local_file(&bin, &photo);

    assert!(!photo.exists());
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({ "ok": true, "recycled": false, "reason": "not supported on this volume" })
    );
}

// 'reports a delete that could not happen at all'
#[test]
fn reports_a_delete_that_could_not_happen_at_all() {
    let dir = tempfile::tempdir().unwrap();
    // A non-empty folder where a file is expected: no file delete can remove it.
    let blocker = dir.path().join("photo.jpg");
    std::fs::create_dir(&blocker).unwrap();
    std::fs::write(blocker.join("inside.txt"), "x").unwrap();
    let bin = RecordingBin::refusing("no bin");

    let result = delete_local_file(&bin, &blocker);

    assert!(!result.ok);
    assert!(result.error.as_deref().is_some_and(|error| !error.is_empty()), "{result:?}");
    assert!(blocker.exists());
}

// 'treats an already-gone file as done'
#[test]
fn treats_an_already_gone_file_as_done() {
    let dir = tempfile::tempdir().unwrap();
    let bin = RecordingBin::refusing("ENOENT");
    let result = delete_local_file(&bin, &dir.path().join("gone.jpg"));
    assert!(result.ok);
}

// ---------------------------------------------------------------------------
// local:clear-folder
// ---------------------------------------------------------------------------

const OUTSIDE: &str = "Path is outside the user home directory.";

fn home_fixture() -> (tempfile::TempDir, PathBuf) {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("home");
    std::fs::create_dir_all(home.join("Atlas").join("photos")).unwrap();
    std::fs::write(home.join("Atlas").join("photos").join("a.jpg"), "a").unwrap();
    std::fs::write(home.join("keep.txt"), "keep").unwrap();
    std::fs::create_dir_all(sandbox.path().join("home-evil")).unwrap();
    std::fs::write(sandbox.path().join("home-evil").join("loot.txt"), "loot").unwrap();
    (sandbox, home)
}

fn refused(home: &Path, folder: &str) {
    let result = clear_local_folder(home, folder);
    assert_eq!(result, LocalOutcome { ok: false, error: Some(OUTSIDE.into()) }, "{folder:?}");
}

#[test]
fn clears_and_recreates_a_folder_inside_home() {
    let (_sandbox, home) = home_fixture();
    let target = home.join("Atlas");

    let result = clear_local_folder(&home, target.to_str().unwrap());

    assert_eq!(result, LocalOutcome { ok: true, error: None });
    assert_eq!(serde_json::to_value(&result).unwrap(), json!({ "ok": true }));
    assert!(target.is_dir());
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(home.join("keep.txt").exists());
}

#[test]
fn refuses_home_itself_and_anything_outside_it() {
    let (sandbox, home) = home_fixture();
    refused(&home, home.to_str().unwrap());
    refused(&home, sandbox.path().to_str().unwrap());
    refused(&home, sandbox.path().join("home-evil").to_str().unwrap());
    refused(&home, home.join("Atlas").join("..").join("..").join("home-evil").to_str().unwrap());
    refused(&home, home.join("Atlas").join("..").to_str().unwrap());
    refused(&home, "");
    refused(&home, &format!("{}\u{0}x", home.join("Atlas").display()));
    assert!(home.join("Atlas").join("photos").join("a.jpg").exists());
    assert!(home.join("keep.txt").exists());
    assert!(sandbox.path().join("home-evil").join("loot.txt").exists());
}

#[test]
fn a_relative_folder_resolves_against_the_current_directory_not_home() {
    let (_sandbox, home) = home_fixture();
    refused(&home, "Atlas");
    assert!(home.join("Atlas").join("photos").join("a.jpg").exists());
}

#[cfg(windows)]
#[test]
fn either_separator_counts_when_climbing_out_on_windows() {
    let (sandbox, home) = home_fixture();
    refused(&home, &format!("{}/Atlas/../../home-evil", home.display()));
    refused(&home, &format!("{}\\Atlas\\..\\..\\home-evil", home.display()));
    assert!(sandbox.path().join("home-evil").join("loot.txt").exists());
}

// ---------------------------------------------------------------------------
// local:exists and local:stat
// ---------------------------------------------------------------------------

#[test]
fn exists_answers_for_strings_only() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, "a").unwrap();
    assert!(local_exists(&json!(file.to_str().unwrap())));
    assert!(local_exists(&json!(dir.path().to_str().unwrap())));
    assert!(!local_exists(&json!(dir.path().join("missing").to_str().unwrap())));
    assert!(!local_exists(&json!("   ")));
    assert!(!local_exists(&json!(42)));
    assert!(!local_exists(&Value::Null));
}

#[test]
fn stat_reports_a_missing_path_as_not_existing() {
    let dir = tempfile::tempdir().unwrap();
    let result = local_stat(&json!(dir.path().join("missing").to_str().unwrap()));
    assert_eq!(serde_json::to_value(&result).unwrap(), json!({ "ok": true, "exists": false }));
}

#[test]
fn stat_refuses_a_blank_or_non_string_path() {
    for value in [json!(""), json!("  "), json!(7), Value::Null] {
        assert_eq!(
            serde_json::to_value(local_stat(&value)).unwrap(),
            json!({ "ok": false, "exists": false, "error": "Invalid path" }),
            "{value}"
        );
    }
}

#[test]
fn stat_reports_size_mtime_and_kind() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    std::fs::write(&file, "0123456789").unwrap();

    let stat = local_stat(&json!(file.to_str().unwrap()));
    assert!(stat.ok && stat.exists);
    assert_eq!(stat.size, Some(10));
    assert_eq!(stat.is_directory, Some(false));
    assert!(stat.mtime.is_some_and(|mtime| mtime > 1_600_000_000_000.0), "{stat:?}");
    let json = serde_json::to_value(&stat).unwrap();
    assert!(json["isDirectory"].is_boolean() && json["mtime"].is_number());

    let folder = local_stat(&json!(dir.path().to_str().unwrap()));
    assert_eq!(folder.is_directory, Some(true));
}
