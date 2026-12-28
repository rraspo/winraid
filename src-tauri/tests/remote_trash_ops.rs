//! Acceptance tests for carrying out trash operations on the fake NAS,
//! mirroring `electron/remote-trash.test.js` and
//! `electron/trash-folder-check.test.js`: what is asserted is where things
//! end up on the NAS, not which calls were made.

mod remote_common;

use remote_common::*;
use serde_json::json;
use winraid_lib::remote::remote_trash::{
    check_trash_folder, list_trash, move_to_trash, purge_trash, restore_from_trash, PurgeFailure, PurgeOutcome,
    RestoreOutcome, TrashFolderCheck,
};
use winraid_lib::remote::trash::{trash_destination, TrashListEntry, TrashRecord, TRASH_DIR, TRASH_META};

const ROOT: &str = "/mnt/user/media";

fn trash() -> String {
    format!("{ROOT}/{TRASH_DIR}")
}

fn read_meta(nas: &FakeNas, id: &str) -> TrashRecord {
    let text = nas.text(&format!("{}/{id}/{TRASH_META}", trash())).expect("meta.json written");
    serde_json::from_str(&text).expect("meta.json parses")
}

fn lower(error: impl ToString) -> String {
    error.to_string().to_lowercase()
}

// ---------------------------------------------------------------------------
// moveToTrash
// ---------------------------------------------------------------------------

// 'moves a file into its own trash entry instead of unlinking it, and records it'
#[tokio::test]
async fn moves_a_file_into_its_own_trash_entry_and_records_it() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "jpeg-bytes");
    let deps = TestDeps::new();

    let moved = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();

    assert_eq!(moved.trash_path, trash_destination(ROOT, &format!("{ROOT}/photos/a.jpg"), "entry1").unwrap());
    assert!(!nas.exists(&format!("{ROOT}/photos/a.jpg")));
    assert_eq!(nas.text(&moved.trash_path).as_deref(), Some("jpeg-bytes"));
    assert!(nas.calls_of("unlink").is_empty());
    assert!(nas.calls_of("rmdir").is_empty());
    assert_eq!(nas.calls_of("rename"), [format!("rename {ROOT}/photos/a.jpg -> {}", moved.trash_path)]);

    let meta = read_meta(&nas, "entry1");
    assert_eq!(
        meta,
        TrashRecord {
            id: "entry1".into(),
            original_path: format!("{ROOT}/photos/a.jpg"),
            name: "a.jpg".into(),
            deleted_at: 1_700_000_000_000,
            size: "jpeg-bytes".len() as u64,
            is_dir: false,
        }
    );
    assert_eq!(moved.entry, meta);
}

// 'moves a whole directory without removing anything, sized by du over exec'
#[tokio::test]
async fn moves_a_whole_directory_sized_by_du_over_exec() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/albums/trip/one.jpg"), "1").file(&format!("{ROOT}/albums/trip/nested/two.jpg"), "2");
    nas.on_exec(|command| {
        if command.starts_with("du ") {
            ran("52428800\t/mnt/user/media/albums/trip\n")
        } else {
            Err(exec_refused())
        }
    });
    let deps = TestDeps::new();

    let moved = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/albums/trip"), true).await.unwrap();

    assert_eq!(nas.commands()[0], format!("du -sb -- '{ROOT}/albums/trip'"));
    assert!(!nas.exists(&format!("{ROOT}/albums/trip")));
    assert_eq!(nas.text(&format!("{}/nested/two.jpg", moved.trash_path)).as_deref(), Some("2"));
    assert!(nas.calls_of("unlink").is_empty());
    assert!(nas.calls_of("rmdir").is_empty());
    let meta = read_meta(&nas, "entry1");
    assert_eq!((meta.name.as_str(), meta.size, meta.is_dir), ("trip", 52_428_800, true));
}

// 'records a directory size of 0 when du does not answer'
#[tokio::test]
async fn records_a_directory_size_of_0_when_du_does_not_answer() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/albums/trip/one.jpg"), "1");
    nas.on_exec(|_| exited(1, ""));
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/albums/trip"), true).await.unwrap();
    assert_eq!(read_meta(&nas, "entry1").size, 0);

    let no_shell = FakeNas::new();
    no_shell.file(&format!("{ROOT}/albums/trip/one.jpg"), "1");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&no_shell), ROOT, &format!("{ROOT}/albums/trip"), true).await.unwrap();
    assert_eq!(read_meta(&no_shell, "entry1").size, 0);
}

// 'keeps two deletes of the same name apart'
#[tokio::test]
async fn keeps_two_deletes_of_the_same_name_apart() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "first").file(&format!("{ROOT}/videos/a.jpg"), "second");
    let deps = TestDeps::new();
    let first = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();
    let second = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/videos/a.jpg"), false).await.unwrap();
    assert_eq!(nas.text(&first.trash_path).as_deref(), Some("first"));
    assert_eq!(nas.text(&second.trash_path).as_deref(), Some("second"));
}

// 'leaves the item where it was, and no empty entry behind, when the move fails'
#[tokio::test]
async fn leaves_the_item_where_it_was_and_no_empty_entry_when_the_move_fails() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "jpeg-bytes");
    nas.fail(Op::Rename, "*", permission_denied());
    let deps = TestDeps::new();

    let error = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap_err();

    assert_eq!(error.to_string(), "Permission denied");
    assert_eq!(nas.text(&format!("{ROOT}/photos/a.jpg")).as_deref(), Some("jpeg-bytes"));
    assert!(!nas.exists(&format!("{}/entry1", trash())));
}

// 'refuses to trash something already in the trash'
#[tokio::test]
async fn refuses_to_trash_something_already_in_the_trash() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/old/a.jpg", trash()), "x");
    nas.on_exec(|_| ran(""));
    let deps = TestDeps::new();
    let error = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{}/old/a.jpg", trash()), false).await.unwrap_err();
    assert!(lower(&error).contains("already in the trash"), "{error}");
    assert!(nas.calls_of("rename").is_empty());
    assert!(nas.commands().is_empty());
}

#[tokio::test]
async fn a_record_that_cannot_be_written_is_only_warned_and_the_item_lists_unrestorable() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "jpeg-bytes");
    nas.fail(Op::WriteFile, "*", failure());
    let deps = TestDeps::new();

    let moved = move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();

    assert_eq!(nas.text(&moved.trash_path).as_deref(), Some("jpeg-bytes"));
    assert!(deps.warnings().iter().any(|warning| warning.contains(&moved.trash_path)), "{:?}", deps.warnings());
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].restorable);
    assert_eq!(entries[0].name, "a.jpg");
}

// ---------------------------------------------------------------------------
// listTrash
// ---------------------------------------------------------------------------

// 'lists recorded entries newest first, each restorable'
#[tokio::test]
async fn lists_recorded_entries_newest_first_each_restorable() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "a").file(&format!("{ROOT}/photos/b.jpg"), "b");
    let deps = TestDeps::with_clock(1_000, 1_000);
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/b.jpg"), false).await.unwrap();

    let entries = list_trash(&*nas, ROOT).await.unwrap();

    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["b.jpg", "a.jpg"]);
    assert_eq!(
        entries[1],
        TrashListEntry {
            id: "entry1".into(),
            original_path: Some(format!("{ROOT}/photos/a.jpg")),
            name: "a.jpg".into(),
            deleted_at: Some(2_000),
            size: 1,
            is_dir: false,
            restorable: true,
        }
    );
}

// 'still lists an entry whose meta.json is missing, marked not restorable'
#[tokio::test]
async fn still_lists_an_entry_whose_meta_json_is_missing() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/orphan/clip.mp4", trash()), "video");
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "orphan");
    assert_eq!(entries[0].name, "clip.mp4");
    assert_eq!(entries[0].original_path, None);
    assert!(!entries[0].restorable);
}

// 'still lists an entry whose meta.json is unreadable, marked not restorable'
#[tokio::test]
async fn still_lists_an_entry_whose_meta_json_is_unreadable() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/garbled/clip.mp4", trash()), "video");
    nas.file(&format!("{}/garbled/{TRASH_META}", trash()), "{\"id\": \"garbled\", \"originalPa");
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].id.as_str(), entries[0].name.as_str(), entries[0].restorable), ("garbled", "clip.mp4", false));
}

// 'treats a manifest pointing outside its own entry as unreadable'
#[tokio::test]
async fn treats_a_manifest_pointing_outside_its_own_entry_as_unreadable() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/tampered/clip.mp4", trash()), "video");
    let record = json!({ "id": "tampered", "originalPath": format!("{ROOT}/clip.mp4"), "name": "../../etc", "deletedAt": 1, "size": 1, "isDir": false });
    nas.file(&format!("{}/tampered/{TRASH_META}", trash()), record.to_string());
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert!(!entries[0].restorable);
}

// 'treats a manifest whose original path climbs out with .. as unreadable'
#[tokio::test]
async fn treats_a_manifest_whose_original_path_climbs_out_as_unreadable() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/climbing/clip.mp4", trash()), "video");
    let record = json!({ "id": "climbing", "originalPath": format!("{ROOT}/../../clip.mp4"), "name": "clip.mp4", "deletedAt": 1, "size": 1, "isDir": false });
    nas.file(&format!("{}/climbing/{TRASH_META}", trash()), record.to_string());
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert!(!entries[0].restorable);
}

// 'returns nothing when the connection has never trashed anything'
#[tokio::test]
async fn returns_nothing_when_the_connection_has_never_trashed_anything() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "a");
    assert_eq!(list_trash(&*nas, ROOT).await.unwrap(), vec![]);
}

#[tokio::test]
async fn a_record_cannot_rename_its_entry_and_its_id_is_the_folder_name() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/real-id/a.jpg", trash()), "a");
    let record = json!({ "id": "../../other", "originalPath": format!("{ROOT}/a.jpg"), "name": "a.jpg", "deletedAt": 5, "size": 1, "isDir": false });
    nas.file(&format!("{}/real-id/{TRASH_META}", trash()), record.to_string());
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    assert_eq!(entries[0].id, "real-id");
    assert!(entries[0].restorable);
}

#[tokio::test]
async fn an_unrecorded_entry_takes_its_date_from_the_folder_and_its_size_from_a_file() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/orphan/clip.mp4", trash()), "12345");
    nas.set_mtime(&format!("{}/orphan", trash()), 1_234);
    nas.dir(&format!("{}/folder-orphan/album", trash()));
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    let orphan = entries.iter().find(|entry| entry.id == "orphan").unwrap();
    assert_eq!((orphan.deleted_at, orphan.size, orphan.is_dir), (Some(1_234_000), 5, false));
    let folder = entries.iter().find(|entry| entry.id == "folder-orphan").unwrap();
    assert_eq!((folder.name.as_str(), folder.size, folder.is_dir), ("album", 0, true));
}

#[tokio::test]
async fn stray_files_in_the_trash_are_not_entries() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/stray.txt", trash()), "x");
    nas.file(&format!("{}/entry1/a.jpg", trash()), "a");
    let entries = list_trash(&*nas, ROOT).await.unwrap();
    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["entry1"]);
}

#[tokio::test]
async fn a_trash_that_cannot_be_read_fails_the_listing() {
    let nas = FakeNas::new();
    nas.dir(&trash()).fail(Op::ReadDir, &trash(), permission_denied());
    assert_eq!(list_trash(&*nas, ROOT).await.unwrap_err().to_string(), "Permission denied");
}

// ---------------------------------------------------------------------------
// restoreFromTrash
// ---------------------------------------------------------------------------

// 'puts an entry back where it came from and clears the entry'
#[tokio::test]
async fn puts_an_entry_back_where_it_came_from_and_clears_the_entry() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "jpeg-bytes");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();

    let result = restore_from_trash(&deps.ctx(&nas), ROOT, "entry1").await.unwrap();

    assert_eq!(result, RestoreOutcome { restored_path: format!("{ROOT}/photos/a.jpg"), renamed: false });
    assert_eq!(nas.text(&format!("{ROOT}/photos/a.jpg")).as_deref(), Some("jpeg-bytes"));
    assert!(!nas.exists(&format!("{}/entry1", trash())));
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({ "restoredPath": format!("{ROOT}/photos/a.jpg"), "renamed": false })
    );
}

// 'lands on a renamed path when something took the original name, leaving that untouched'
#[tokio::test]
async fn lands_on_a_renamed_path_when_something_took_the_original_name() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "deleted-version");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "new-version");

    let result = restore_from_trash(&deps.ctx(&nas), ROOT, "entry1").await.unwrap();

    assert_eq!(result, RestoreOutcome { restored_path: format!("{ROOT}/photos/a (restored).jpg"), renamed: true });
    assert_eq!(nas.text(&format!("{ROOT}/photos/a.jpg")).as_deref(), Some("new-version"));
    assert_eq!(nas.text(&format!("{ROOT}/photos/a (restored).jpg")).as_deref(), Some("deleted-version"));
}

// 'recreates the folder it came from when that folder is gone too'
#[tokio::test]
async fn recreates_the_folder_it_came_from_when_that_folder_is_gone_too() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/2024/a.jpg"), "jpeg-bytes");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/2024/a.jpg"), false).await.unwrap();
    nas.remove(&format!("{ROOT}/photos"));
    assert!(nas.paths().iter().all(|path| !path.starts_with(&format!("{ROOT}/photos"))));

    restore_from_trash(&deps.ctx(&nas), ROOT, "entry1").await.unwrap();

    assert_eq!(nas.text(&format!("{ROOT}/photos/2024/a.jpg")).as_deref(), Some("jpeg-bytes"));
}

// 'refuses to restore an entry with no readable record, and leaves it in the trash'
#[tokio::test]
async fn refuses_to_restore_an_entry_with_no_readable_record() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/orphan/clip.mp4", trash()), "video");
    let deps = TestDeps::new();
    let error = restore_from_trash(&deps.ctx(&nas), ROOT, "orphan").await.unwrap_err();
    assert!(lower(&error).contains("cannot be restored"), "{error}");
    assert!(nas.calls_of("rename").is_empty());
    assert_eq!(nas.text(&format!("{}/orphan/clip.mp4", trash())).as_deref(), Some("video"));
}

// 'rejects an id that is not a single entry name' (restore)
#[tokio::test]
async fn restore_rejects_an_id_that_is_not_a_single_entry_name() {
    let nas = FakeNas::new();
    let deps = TestDeps::new();
    let error = restore_from_trash(&deps.ctx(&nas), ROOT, "../photos").await.unwrap_err();
    assert!(lower(&error).contains("invalid trash entry"), "{error}");
}

#[tokio::test]
async fn restore_rejects_every_traversal_shaped_id_without_touching_the_nas() {
    let nas = FakeNas::new();
    let deps = TestDeps::new();
    for id in ["..", ".", "", "a/b", "a\\b", "x\u{0}", "../../etc/passwd"] {
        let error = restore_from_trash(&deps.ctx(&nas), ROOT, id).await.unwrap_err();
        assert_eq!(error.to_string(), "Invalid trash entry", "{id:?}");
    }
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn a_restored_folder_comes_back_whole() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/albums/trip/one.jpg"), "1").file(&format!("{ROOT}/albums/trip/nested/two.jpg"), "2");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/albums/trip"), true).await.unwrap();
    let result = restore_from_trash(&deps.ctx(&nas), ROOT, "entry1").await.unwrap();
    assert_eq!(result.restored_path, format!("{ROOT}/albums/trip"));
    assert_eq!(nas.text(&format!("{ROOT}/albums/trip/nested/two.jpg")).as_deref(), Some("2"));
}

// ---------------------------------------------------------------------------
// purgeTrash
// ---------------------------------------------------------------------------

// 'permanently deletes one entry, including one with no record'
#[tokio::test]
async fn permanently_deletes_one_entry_including_one_with_no_record() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "a").file(&format!("{}/orphan/clip.mp4", trash()), "video");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();

    assert_eq!(purge_trash(&*nas, ROOT, Some("orphan")).await.unwrap(), PurgeOutcome { purged: 1, errors: vec![] });
    assert!(!nas.exists(&format!("{}/orphan", trash())));
    assert!(nas.exists(&format!("{}/entry1", trash())));
}

// 'empties the whole trash'
#[tokio::test]
async fn empties_the_whole_trash() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "a").file(&format!("{ROOT}/albums/trip/one.jpg"), "1");
    let deps = TestDeps::new();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/photos/a.jpg"), false).await.unwrap();
    move_to_trash(&deps.ctx(&nas), ROOT, &format!("{ROOT}/albums/trip"), true).await.unwrap();

    assert_eq!(purge_trash(&*nas, ROOT, None).await.unwrap(), PurgeOutcome { purged: 2, errors: vec![] });
    assert_eq!(list_trash(&*nas, ROOT).await.unwrap(), vec![]);
}

// 'reports an empty trash as nothing purged'
#[tokio::test]
async fn reports_an_empty_trash_as_nothing_purged() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/a.jpg"), "a");
    assert_eq!(purge_trash(&*nas, ROOT, None).await.unwrap(), PurgeOutcome { purged: 0, errors: vec![] });
}

// 'rejects an id that is not a single entry name' (purge)
#[tokio::test]
async fn purge_rejects_an_id_that_is_not_a_single_entry_name() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/photos/a.jpg"), "a");
    let error = purge_trash(&*nas, ROOT, Some("..")).await.unwrap_err();
    assert!(lower(&error).contains("invalid trash entry"), "{error}");
    assert!(nas.exists(&format!("{ROOT}/photos/a.jpg")));
}

#[tokio::test]
async fn emptying_the_trash_reports_what_could_not_be_removed_and_carries_on() {
    let nas = FakeNas::new();
    nas.file(&format!("{}/stray.txt", trash()), "x");
    nas.file(&format!("{}/entry1/a.jpg", trash()), "a");
    nas.fail(Op::Unlink, &format!("{}/stray.txt", trash()), failure());

    let outcome = purge_trash(&*nas, ROOT, None).await.unwrap();

    assert_eq!(outcome, PurgeOutcome { purged: 1, errors: vec![PurgeFailure { id: "stray.txt".into(), error: "Failure".into() }] });
    assert!(!nas.exists(&format!("{}/entry1", trash())));
    assert_eq!(
        serde_json::to_value(&outcome).unwrap(),
        json!({ "purged": 1, "errors": [{ "id": "stray.txt", "error": "Failure" }] })
    );
}

// ---------------------------------------------------------------------------
// trash-folder-check.test.js
// ---------------------------------------------------------------------------

fn probe_id() -> String {
    "probe1".to_string()
}

fn check(ok: bool, error: Option<&str>) -> TrashFolderCheck {
    TrashFolderCheck { ok, error: error.map(str::to_string) }
}

// 'accepts a folder a file can be renamed into, and leaves no probe behind'
#[tokio::test]
async fn accepts_a_folder_a_file_can_be_renamed_into_and_leaves_no_probe() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir(&format!("{ROOT}/keep"));

    let result = check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/keep")).await;

    assert_eq!(result, check(true, None));
    assert_eq!(serde_json::to_value(&result).unwrap(), json!({ "ok": true }));
    assert!(!nas.calls_of("rename").is_empty());
    assert!(nas.is_dir(&format!("{ROOT}/keep/{TRASH_DIR}")));
    assert_eq!(nas.files(), Vec::<String>::new());
}

// 'accepts the connection’s own folder'
#[tokio::test]
async fn accepts_the_connections_own_folder() {
    let nas = FakeNas::new();
    nas.dir(ROOT);
    assert_eq!(check_trash_folder(&*nas, &probe_id, ROOT, ROOT).await, check(true, None));
}

// 'refuses a folder the file would have to be copied into, and says why'
#[tokio::test]
async fn refuses_a_folder_the_file_would_have_to_be_copied_into() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir("/mnt/cache/trash").fail(Op::Rename, "*", failure());

    let result = check_trash_folder(&*nas, &probe_id, ROOT, "/mnt/cache/trash").await;

    assert!(!result.ok);
    let message = result.error.unwrap().to_lowercase();
    assert!(message.contains("copy") || message.contains("copied"), "{message}");
    assert_eq!(nas.files(), Vec::<String>::new());
}

// 'refuses a folder it has no permission to write to, and says that instead'
#[tokio::test]
async fn refuses_a_folder_it_has_no_permission_to_write_to() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir("/srv/locked").fail(Op::Rename, "*", permission_denied());

    let result = check_trash_folder(&*nas, &probe_id, ROOT, "/srv/locked").await;

    assert!(!result.ok);
    assert!(result.error.unwrap().to_lowercase().contains("permission"));
    assert_eq!(nas.files(), Vec::<String>::new());
}

// 'refuses a folder that does not exist rather than creating it'
#[tokio::test]
async fn refuses_a_folder_that_does_not_exist_rather_than_creating_it() {
    let nas = FakeNas::new();
    nas.dir(ROOT);
    let result = check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/nowhere")).await;
    assert_eq!(result, check(false, Some("That folder does not exist.")));
    assert!(!nas.exists(&format!("{ROOT}/nowhere")));
}

// 'refuses a path that is not an absolute remote folder, without touching the NAS'
#[tokio::test]
async fn refuses_a_path_that_is_not_an_absolute_remote_folder() {
    for folder in ["", "relative/trash", "/mnt/user/../etc"] {
        let nas = FakeNas::new();
        nas.dir(ROOT);
        let result = check_trash_folder(&*nas, &probe_id, ROOT, folder).await;
        assert_eq!(result, check(false, Some("Enter an absolute remote folder.")), "{folder:?}");
        assert!(nas.calls_of("write_file").is_empty());
        assert!(nas.calls_of("rename").is_empty());
    }
}

// 'refuses a folder inside an existing trash'
#[tokio::test]
async fn refuses_a_folder_inside_an_existing_trash() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir(&format!("{ROOT}/{TRASH_DIR}/entry1"));
    let result = check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/{TRASH_DIR}/entry1")).await;
    assert_eq!(result, check(false, Some("Choose a folder outside an existing trash.")));
    assert!(nas.calls_of("rename").is_empty());
}

#[tokio::test]
async fn refuses_a_path_that_is_a_file() {
    let nas = FakeNas::new();
    nas.file(&format!("{ROOT}/notes.txt"), "x");
    let result = check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/notes.txt")).await;
    assert_eq!(result, check(false, Some("That path is not a folder.")));
    assert!(nas.calls_of("write_file").is_empty());
}

#[tokio::test]
async fn a_probe_that_cannot_be_written_is_named() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir(&format!("{ROOT}/keep")).fail(Op::WriteFile, "*", permission_denied());
    let result = check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/keep")).await;
    assert_eq!(result, check(false, Some("Permission denied")));
    assert!(nas.calls_of("rename").is_empty());
}

#[tokio::test]
async fn the_probe_is_named_after_the_fresh_id_and_written_in_the_connection_folder() {
    let nas = FakeNas::new();
    nas.dir(ROOT).dir(&format!("{ROOT}/keep"));
    check_trash_folder(&*nas, &probe_id, ROOT, &format!("{ROOT}/keep")).await;
    assert_eq!(nas.calls_of("write_file"), [format!("write_file {ROOT}/.winraid-trash-check-probe1")]);
    assert_eq!(
        nas.calls_of("rename"),
        [format!("rename {ROOT}/.winraid-trash-check-probe1 -> {ROOT}/keep/{TRASH_DIR}/.winraid-trash-check-probe1")]
    );
}
