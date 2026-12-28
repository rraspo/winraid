//! Acceptance tests for the single-path remote writes: move, mirroring
//! `electron/remote-move.test.js`; copy, mirroring
//! `electron/remote-copy.test.js`; delete, mirroring
//! `electron/remote-delete.test.js` (end state on the fake NAS rather than
//! mocked calls); and the `remote:mkdir` handler.

mod remote_common;

use remote_common::*;
use serde_json::json;
use winraid_lib::remote::ops::{
    copy_remote_path, delete_remote, make_dir, move_remote_path, DeleteOutcome, PathOpOutcome, NO_EXEC_MESSAGE,
};
use winraid_lib::remote::trash::TRASH_DIR;

const SRC: &str = "/mnt/user/media/photos/a.jpg";
const DST: &str = "/mnt/user/media/archive/a.jpg";

fn outcome(ok: bool, error: Option<&str>, via: &'static str) -> PathOpOutcome {
    PathOpOutcome { ok, error: error.map(str::to_string), via }
}

/// A NAS holding SRC and an empty destination folder.
fn nas_with_source() -> std::sync::Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.file(SRC, "jpeg-bytes").dir("/mnt/user/media/archive");
    nas
}

// ---------------------------------------------------------------------------
// remote-move.test.js
// ---------------------------------------------------------------------------

// 'moves with a quoted mv over SSH when the shell allows it'
#[tokio::test]
async fn moves_with_a_quoted_mv_over_ssh_when_the_shell_allows_it() {
    let nas = nas_with_source();
    nas.on_exec(|_| ran(""));
    let warnings = Warnings::default();

    let result = move_remote_path(&*nas, SRC, DST, &|message: &str| warnings.push(message)).await;

    assert_eq!(result, outcome(true, None, "ssh mv"));
    assert_eq!(nas.commands(), [format!("mv -- '{SRC}' '{DST}'")]);
    assert!(nas.calls_of("rename").is_empty());
}

// 'falls back to an SFTP rename when mv exits non-zero'
#[tokio::test]
async fn falls_back_to_an_sftp_rename_when_mv_exits_non_zero() {
    let nas = nas_with_source();
    nas.on_exec(|_| exited(1, "not permitted"));
    let warnings = Warnings::default();

    let result = move_remote_path(&*nas, SRC, DST, &|message: &str| warnings.push(message)).await;

    assert_eq!(result, outcome(true, None, "sftp rename"));
    assert_eq!(nas.calls_of("rename"), [format!("rename {SRC} -> {DST}")]);
    assert_eq!(nas.text(DST).as_deref(), Some("jpeg-bytes"));
    assert!(warnings.all()[0].contains("not permitted"), "{:?}", warnings.all());
}

// 'falls back to an SFTP rename when exec itself is refused'
#[tokio::test]
async fn falls_back_to_an_sftp_rename_when_exec_itself_is_refused() {
    let nas = nas_with_source();
    nas.on_exec(|_| Err(exec_refused()));
    let result = move_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(true, None, "sftp rename"));
}

// 'uses the SFTP rename when there is no SSH client at all'
#[tokio::test]
async fn uses_the_sftp_rename_when_there_is_no_ssh_client_at_all() {
    let nas = nas_with_source();
    let result = move_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(true, None, "sftp rename"));
}

// 'reports the rename error when both paths fail'
#[tokio::test]
async fn reports_the_rename_error_when_both_paths_fail() {
    let nas = nas_with_source();
    nas.on_exec(|_| exited(1, "")).fail(Op::Rename, SRC, failure());
    let result = move_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(false, Some("Failure"), "sftp rename"));
}

#[tokio::test]
async fn falls_back_to_an_sftp_rename_when_the_exec_stream_is_lost() {
    let nas = nas_with_source();
    nas.on_exec(|_| Err(channel_lost("connection lost")));
    let warnings = Warnings::default();
    let result = move_remote_path(&*nas, SRC, DST, &|message: &str| warnings.push(message)).await;
    assert_eq!(result, outcome(true, None, "sftp rename"));
    assert!(!warnings.all().is_empty());
}

#[tokio::test]
async fn a_name_with_quotes_is_escaped_on_the_mv_line() {
    let nas = FakeNas::new();
    nas.file("/mnt/user/media/it's $(x).jpg", "x");
    nas.on_exec(|_| ran(""));
    move_remote_path(&*nas, "/mnt/user/media/it's $(x).jpg", "/mnt/user/media/b.jpg", &|_: &str| {}).await;
    let command = &nas.commands()[0];
    assert_eq!(command, "mv -- '/mnt/user/media/it'\\''s $(x).jpg' '/mnt/user/media/b.jpg'");
    assert!(!outside_quotes(command).contains("$(x)"));
}

#[tokio::test]
async fn a_path_that_cannot_be_quoted_never_reaches_the_shell() {
    let nas = FakeNas::new();
    nas.file("/mnt/user/media/a\nb.jpg", "x");
    nas.on_exec(|_| ran(""));
    let result = move_remote_path(&*nas, "/mnt/user/media/a\nb.jpg", "/mnt/user/media/b.jpg", &|_: &str| {}).await;
    assert_eq!(result, outcome(true, None, "sftp rename"));
    assert!(nas.commands().is_empty());
}

#[test]
fn a_move_outcome_serialises_to_the_js_shape() {
    assert_eq!(serde_json::to_value(outcome(true, None, "ssh mv")).unwrap(), json!({ "ok": true, "via": "ssh mv" }));
    assert_eq!(
        serde_json::to_value(outcome(false, Some("Failure"), "sftp rename")).unwrap(),
        json!({ "ok": false, "error": "Failure", "via": "sftp rename" })
    );
}

// ---------------------------------------------------------------------------
// remote-copy.test.js
// ---------------------------------------------------------------------------

// 'copies with a quoted cp -r over SSH when the shell allows it'
#[tokio::test]
async fn copies_with_a_quoted_cp_r_over_ssh() {
    let nas = nas_with_source();
    nas.on_exec(|_| ran(""));
    let result = copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(true, None, "ssh cp"));
    assert_eq!(nas.commands(), [format!("cp -r -- '{SRC}' '{DST}'")]);
}

// 'reports the exact cp failure when the command runs but exits non-zero (stale source, permission failure)'
#[tokio::test]
async fn reports_the_exact_cp_failure_when_cp_exits_non_zero() {
    let nas = nas_with_source();
    nas.on_exec(|_| exited(1, "cp: cannot stat 'a.jpg': No such file or directory\n"));
    let warnings = Warnings::default();
    let result = copy_remote_path(&*nas, SRC, DST, &|message: &str| warnings.push(message)).await;
    assert!(!result.ok);
    assert_eq!(result.error.as_deref(), Some("cp: cannot stat 'a.jpg': No such file or directory"));
    assert_eq!(result.via, "ssh cp");
    assert_ne!(result.error.as_deref(), Some(NO_EXEC_MESSAGE));
}

// 'reports a generic exit message when cp fails with no stderr'
#[tokio::test]
async fn reports_a_generic_exit_message_when_cp_fails_with_no_stderr() {
    let nas = nas_with_source();
    nas.on_exec(|_| exited(2, ""));
    let result = copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(false, Some("cp exited with code 2"), "ssh cp"));
}

// 'fails with the actionable no-exec message when exec itself is refused (restricted / internal-sftp shell)'
#[tokio::test]
async fn fails_with_the_no_exec_message_when_exec_is_refused() {
    let nas = nas_with_source();
    nas.on_exec(|_| Err(exec_refused()));
    let result = copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(false, Some(NO_EXEC_MESSAGE), "ssh cp"));
    let message = result.error.unwrap().to_lowercase();
    assert!(message.contains("cannot run commands on the server"));
    assert!(message.contains("cut and paste still works"));
}

// 'fails the same way when the exec stream itself errors mid-flight'
#[tokio::test]
async fn fails_the_same_way_when_the_exec_stream_errors_mid_flight() {
    let nas = nas_with_source();
    nas.on_exec(|_| Err(channel_lost("connection lost")));
    let result = copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(false, Some(NO_EXEC_MESSAGE), "ssh cp"));
}

// 'fails with the no-exec message when there is no SSH client at all'
#[tokio::test]
async fn fails_with_the_no_exec_message_when_there_is_no_ssh_client() {
    let nas = nas_with_source();
    let result = copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    assert_eq!(result, outcome(false, Some(NO_EXEC_MESSAGE), "ssh cp"));
}

#[tokio::test]
async fn a_copy_never_falls_back_to_anything_over_sftp() {
    let nas = nas_with_source();
    nas.on_exec(|_| exited(1, "boom"));
    copy_remote_path(&*nas, SRC, DST, &|_: &str| {}).await;
    let sftp_calls: Vec<String> = nas.calls().into_iter().filter(|call| !call.starts_with("exec ")).collect();
    assert!(sftp_calls.is_empty(), "{sftp_calls:?}");
    assert!(nas.exists(SRC));
    assert!(!nas.exists(DST));
}

#[test]
fn the_no_exec_message_matches_the_electron_build() {
    assert_eq!(
        NO_EXEC_MESSAGE,
        "This connection cannot run commands on the server, so files cannot be copied here. Cut and paste still works on this connection."
    );
}

// ---------------------------------------------------------------------------
// remote-delete.test.js
// ---------------------------------------------------------------------------

const PHOTO: &str = "/mnt/user/media/a.jpg";
const ALBUM: &str = "/mnt/user/media/album";

fn no_trash_anywhere(nas: &FakeNas) -> bool {
    nas.paths().iter().all(|path| !path.contains(TRASH_DIR))
}

// 'a connection with no trash folder' > 'deletes a file permanently'
#[tokio::test]
async fn deletes_a_file_permanently_without_a_trash_folder() {
    let nas = FakeNas::new();
    nas.file(PHOTO, "jpeg");
    let deps = TestDeps::new();

    let result = delete_remote(&deps.ctx(&nas), None, PHOTO, false).await.unwrap();

    assert_eq!(nas.calls_of("unlink"), [format!("unlink {PHOTO}")]);
    assert!(!nas.exists(PHOTO));
    assert!(no_trash_anywhere(&nas));
    assert_eq!(result, DeleteOutcome { ok: true, trashed: false, trash_path: None });
    assert_eq!(serde_json::to_value(&result).unwrap(), json!({ "ok": true, "trashed": false }));
}

// 'a connection with no trash folder' > 'deletes a folder and everything in it permanently'
#[tokio::test]
async fn deletes_a_folder_and_everything_in_it_permanently() {
    let nas = FakeNas::new();
    nas.file(&format!("{ALBUM}/one.jpg"), "1").file(&format!("{ALBUM}/nested/two.jpg"), "2");
    let deps = TestDeps::new();

    let result = delete_remote(&deps.ctx(&nas), None, ALBUM, true).await.unwrap();

    assert!(nas.paths().iter().all(|path| !path.starts_with(ALBUM)), "{:?}", nas.paths());
    assert!(no_trash_anywhere(&nas));
    assert_eq!(result, DeleteOutcome { ok: true, trashed: false, trash_path: None });
}

// 'a connection with no trash folder' > 'treats a blank folder as no folder'
#[tokio::test]
async fn treats_a_blank_folder_as_no_folder() {
    let nas = FakeNas::new();
    nas.file(PHOTO, "jpeg");
    let deps = TestDeps::new();
    let result = delete_remote(&deps.ctx(&nas), Some("   "), PHOTO, false).await.unwrap();
    assert!(!result.trashed);
    assert!(!nas.exists(PHOTO));
    assert!(no_trash_anywhere(&nas));
}

// 'a connection with a trash folder' > 'moves the item into that folder’s trash instead of deleting it'
#[tokio::test]
async fn moves_the_item_into_the_folders_trash_instead_of_deleting_it() {
    let nas = FakeNas::new();
    nas.file("/mnt/user/media/photos/a.jpg", "jpeg");
    let deps = TestDeps::new();

    let result = delete_remote(&deps.ctx(&nas), Some("/mnt/user/media"), "/mnt/user/media/photos/a.jpg", false).await.unwrap();

    let trash_path = "/mnt/user/media/.winraid-trash/entry1/a.jpg";
    assert_eq!(result, DeleteOutcome { ok: true, trashed: true, trash_path: Some(trash_path.into()) });
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({ "ok": true, "trashed": true, "trashPath": trash_path })
    );
    assert_eq!(nas.text(trash_path).as_deref(), Some("jpeg"));
    assert!(!nas.exists("/mnt/user/media/photos/a.jpg"));
    assert!(nas.calls_of("unlink").is_empty());
}

// 'a connection with a trash folder' > 'never falls back to a permanent delete when the move into the trash fails'
#[tokio::test]
async fn never_falls_back_to_a_permanent_delete_when_the_trash_move_fails() {
    let nas = FakeNas::new();
    nas.file(&format!("{ALBUM}/one.jpg"), "1");
    nas.fail(Op::Rename, ALBUM, failure());
    let deps = TestDeps::new();

    let error = delete_remote(&deps.ctx(&nas), Some("/mnt/user/media"), ALBUM, true).await.unwrap_err();

    assert_eq!(error.to_string(), "Failure");
    assert_eq!(nas.text(&format!("{ALBUM}/one.jpg")).as_deref(), Some("1"));
    assert!(nas.calls_of("unlink").is_empty());
    assert!(nas.calls_of("rmdir").iter().all(|call| call.contains(TRASH_DIR)), "{:?}", nas.calls_of("rmdir"));
}

#[tokio::test]
async fn delete_refuses_an_invalid_path_without_touching_the_nas() {
    let nas = FakeNas::new();
    nas.file(PHOTO, "jpeg");
    let deps = TestDeps::new();
    for path in ["a.jpg", "/mnt/user/../user/media/a.jpg", ""] {
        let error = delete_remote(&deps.ctx(&nas), None, path, false).await.unwrap_err();
        assert_eq!(error.to_string(), "Invalid remote path", "{path:?}");
    }
    assert!(nas.calls().is_empty());
    assert!(nas.exists(PHOTO));
}

#[tokio::test]
async fn a_permanent_delete_reports_the_server_error() {
    let nas = FakeNas::new();
    nas.file(PHOTO, "jpeg").fail(Op::Unlink, PHOTO, permission_denied());
    let deps = TestDeps::new();
    let error = delete_remote(&deps.ctx(&nas), None, PHOTO, false).await.unwrap_err();
    assert_eq!(error.to_string(), "Permission denied");
    assert!(nas.exists(PHOTO));
}

// ---------------------------------------------------------------------------
// make_dir (the remote:mkdir handler)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn creates_a_folder() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media");
    make_dir(&*nas, "/mnt/user/media/new folder").await.unwrap();
    assert!(nas.is_dir("/mnt/user/media/new folder"));
}

#[tokio::test]
async fn creating_over_an_existing_path_or_under_a_missing_parent_fails_with_the_server_message() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/photos");
    assert_eq!(make_dir(&*nas, "/mnt/user/media/photos").await.unwrap_err().to_string(), "Failure");
    assert_eq!(make_dir(&*nas, "/mnt/user/media/missing/x").await.unwrap_err().to_string(), "No such file");
}

#[tokio::test]
async fn make_dir_refuses_an_invalid_path_without_touching_the_nas() {
    let nas = FakeNas::new();
    for path in ["new", "/mnt/user/media/../../etc/x", "/mnt/a\u{0}b"] {
        assert_eq!(make_dir(&*nas, path).await.unwrap_err().to_string(), "Invalid remote path", "{path:?}");
    }
    assert!(nas.calls().is_empty());
}
