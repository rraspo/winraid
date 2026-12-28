//! Acceptance tests for the native pickers (`dialog:selectFolder`,
//! `dialog:select-download-path`) and "show in folder" (`local:reveal`). The
//! dialogs and Explorer are fakes that record what they were asked.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use winraid_lib::pickers::{
    local_reveal, select_download_path, select_folder, FileManager, Pickers, DOWNLOAD_FOLDER_TITLE,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Folder { title: Option<String>, can_create: bool },
    Save { default_name: Option<String> },
}

/// A user who picks `answer` (or cancels, with `None`) in whichever dialog
/// opens.
struct FakePickers {
    answer: Option<PathBuf>,
    asked: RefCell<Vec<Asked>>,
}

impl FakePickers {
    fn picking(path: &str) -> FakePickers {
        FakePickers { answer: Some(PathBuf::from(path)), asked: RefCell::new(Vec::new()) }
    }

    fn cancelling() -> FakePickers {
        FakePickers { answer: None, asked: RefCell::new(Vec::new()) }
    }

    fn asked(&self) -> Vec<Asked> {
        self.asked.borrow().clone()
    }
}

impl Pickers for FakePickers {
    fn pick_folder(&self, title: Option<&str>, can_create: bool) -> Option<PathBuf> {
        self.asked.borrow_mut().push(Asked::Folder { title: title.map(str::to_string), can_create });
        self.answer.clone()
    }

    fn pick_save_path(&self, default_name: Option<&str>) -> Option<PathBuf> {
        self.asked.borrow_mut().push(Asked::Save { default_name: default_name.map(str::to_string) });
        self.answer.clone()
    }
}

// ---------------------------------------------------------------------------
// dialog:selectFolder
// ---------------------------------------------------------------------------

#[test]
fn the_folder_picker_returns_the_chosen_folder_as_text() {
    let pickers = FakePickers::picking("D:\\Backups\\Photos");

    assert_eq!(select_folder(&pickers), json!("D:\\Backups\\Photos"));
    assert_eq!(pickers.asked(), [Asked::Folder { title: None, can_create: false }]);
}

#[test]
fn a_cancelled_folder_picker_returns_null() {
    let pickers = FakePickers::cancelling();

    assert_eq!(select_folder(&pickers), Value::Null);
    assert_eq!(pickers.asked().len(), 1, "the dialog is not reopened");
}

// ---------------------------------------------------------------------------
// dialog:select-download-path
// ---------------------------------------------------------------------------

#[test]
fn a_folder_download_asks_for_a_destination_folder_with_the_create_button() {
    let pickers = FakePickers::picking("D:\\Downloads\\NAS");

    let reply = select_download_path(&pickers, &json!("Holiday"), &json!(true));

    assert_eq!(reply, json!("D:\\Downloads\\NAS"));
    assert_eq!(
        pickers.asked(),
        [Asked::Folder { title: Some(DOWNLOAD_FOLDER_TITLE.to_string()), can_create: true }],
        "the proposed name means nothing for a folder"
    );
    assert_eq!(DOWNLOAD_FOLDER_TITLE, "Choose download destination");
}

#[test]
fn a_file_download_asks_for_a_save_path_proposing_the_name() {
    let pickers = FakePickers::picking("D:\\Downloads\\photo.jpg");

    let reply = select_download_path(&pickers, &json!("photo.jpg"), &json!(false));

    assert_eq!(reply, json!("D:\\Downloads\\photo.jpg"));
    assert_eq!(pickers.asked(), [Asked::Save { default_name: Some("photo.jpg".to_string()) }]);
}

#[test]
fn any_falsy_is_dir_means_a_file_and_any_truthy_one_a_folder() {
    for falsy in [json!(false), json!(0), json!(""), Value::Null] {
        let pickers = FakePickers::picking("x");
        select_download_path(&pickers, &json!("a.bin"), &falsy);
        assert_eq!(pickers.asked(), [Asked::Save { default_name: Some("a.bin".into()) }], "{falsy}");
    }
    for truthy in [json!(true), json!(1), json!("yes"), json!({}), json!([])] {
        let pickers = FakePickers::picking("x");
        select_download_path(&pickers, &json!("a.bin"), &truthy);
        assert!(matches!(pickers.asked()[0], Asked::Folder { .. }), "{truthy}");
    }
}

#[test]
fn a_missing_or_empty_proposed_name_proposes_nothing() {
    for name in [Value::Null, json!(""), json!(5), json!(["a.jpg"])] {
        let pickers = FakePickers::picking("x");
        select_download_path(&pickers, &name, &json!(false));
        assert_eq!(pickers.asked(), [Asked::Save { default_name: None }], "{name}");
    }
}

#[test]
fn cancelling_either_download_dialog_returns_null() {
    for is_dir in [json!(true), json!(false)] {
        let pickers = FakePickers::cancelling();
        assert_eq!(select_download_path(&pickers, &json!("a.bin"), &is_dir), Value::Null, "{is_dir}");
        assert_eq!(pickers.asked().len(), 1);
    }
}

// ---------------------------------------------------------------------------
// local:reveal
// ---------------------------------------------------------------------------

struct FakeManager {
    revealed: RefCell<Vec<PathBuf>>,
    failure: Option<&'static str>,
}

impl FakeManager {
    fn working() -> FakeManager {
        FakeManager { revealed: RefCell::new(Vec::new()), failure: None }
    }

    fn broken(message: &'static str) -> FakeManager {
        FakeManager { revealed: RefCell::new(Vec::new()), failure: Some(message) }
    }

    fn revealed(&self) -> Vec<PathBuf> {
        self.revealed.borrow().clone()
    }
}

impl FileManager for FakeManager {
    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.revealed.borrow_mut().push(path.to_path_buf());
        match self.failure {
            Some(message) => Err(message.to_string()),
            None => Ok(()),
        }
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.components().eq(right.components())
}

#[test]
fn reveals_an_existing_file_and_says_ok() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("clip.mp4");
    fs::write(&file, "x").unwrap();
    let manager = FakeManager::working();

    let reply = local_reveal(&manager, &json!(file.to_str().unwrap()));

    assert_eq!(reply, json!({ "ok": true }));
    assert_eq!(manager.revealed().len(), 1);
    assert!(same_path(&manager.revealed()[0], &file), "{:?}", manager.revealed());
}

#[test]
fn reveals_an_existing_folder_too() {
    let temp = tempfile::tempdir().unwrap();
    let manager = FakeManager::working();

    let reply = local_reveal(&manager, &json!(temp.path().to_str().unwrap()));

    assert_eq!(reply, json!({ "ok": true }));
    assert_eq!(manager.revealed().len(), 1);
}

#[test]
fn the_path_is_resolved_before_it_is_checked_and_revealed() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("clip.mp4");
    fs::write(&file, "x").unwrap();
    let wandering = temp.path().join("no-such-folder").join("..").join("clip.mp4");
    let manager = FakeManager::working();

    let reply = local_reveal(&manager, &json!(wandering.to_str().unwrap()));

    assert_eq!(reply, json!({ "ok": true }));
    assert!(same_path(&manager.revealed()[0], &file), "{:?}", manager.revealed());
    assert!(!manager.revealed()[0].components().any(|part| part.as_os_str() == ".."), "{:?}", manager.revealed());
}

#[test]
fn a_path_that_is_gone_says_so_and_reveals_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let manager = FakeManager::working();

    let reply = local_reveal(&manager, &json!(temp.path().join("deleted.mp4").to_str().unwrap()));

    assert_eq!(reply, json!({ "ok": false, "error": "Local path no longer exists." }));
    assert!(manager.revealed().is_empty());
}

#[test]
fn a_blank_or_non_text_path_is_a_plain_failure_without_an_error_message() {
    for path in [Value::Null, json!(""), json!("   "), json!("\t\n"), json!(5), json!(["C:\\a"]), json!({})] {
        let manager = FakeManager::working();

        let reply = local_reveal(&manager, &path);

        assert_eq!(reply, json!({ "ok": false }), "{path}");
        assert!(reply.get("error").is_none(), "{path}");
        assert!(manager.revealed().is_empty(), "{path}");
    }
}

#[test]
fn a_file_manager_that_fails_is_reported_not_swallowed() {
    let temp = tempfile::tempdir().unwrap();
    let manager = FakeManager::broken("Explorer could not be started");

    let reply = local_reveal(&manager, &json!(temp.path().to_str().unwrap()));

    assert_eq!(reply, json!({ "ok": false, "error": "Explorer could not be started" }));
    assert_eq!(manager.revealed().len(), 1);
}
