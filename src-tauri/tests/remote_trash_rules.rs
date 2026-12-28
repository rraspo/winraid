//! Acceptance tests for the trash decisions, mirroring
//! `electron/trash.test.js` and `electron/trash-context.test.js`, plus the
//! entry-id and destination refusals the JS functions enforce.

use serde_json::{json, Value};
use winraid_lib::remote::trash::{
    entry_dir, expired_entries, is_path_segment, resolve_trash_folder, restore_destination, trash_context_for,
    trash_destination, trash_root, trash_size, TrashContext, TrashListEntry, DAY_MS, MAX_RESTORE_ATTEMPTS, TRASH_DIR,
    TRASH_META,
};

const ROOT: &str = "/mnt/user/media";

fn entry(id: &str, deleted_at: Option<i64>, size: u64) -> TrashListEntry {
    TrashListEntry {
        id: id.into(),
        original_path: Some(format!("{ROOT}/{id}.jpg")),
        name: format!("{id}.jpg"),
        deleted_at,
        size,
        is_dir: false,
        restorable: true,
    }
}

#[test]
fn names_match_the_electron_build() {
    assert_eq!(TRASH_DIR, ".winraid-trash");
    assert_eq!(TRASH_META, "meta.json");
    assert_eq!(MAX_RESTORE_ATTEMPTS, 1000);
    assert_eq!(DAY_MS, 86_400_000);
}

// ---------------------------------------------------------------------------
// trash.test.js: where a deleted file goes
// ---------------------------------------------------------------------------

// 'moves it inside the connection’s own trash folder'
#[test]
fn moves_it_inside_the_connections_own_trash_folder() {
    let dest = trash_destination(ROOT, "/mnt/user/media/photos/a.jpg", "abc123").unwrap();
    assert!(dest.starts_with(&format!("{ROOT}/{TRASH_DIR}/")), "{dest}");
}

// 'keeps the file’s own name, so the trash is readable'
#[test]
fn keeps_the_files_own_name() {
    let dest = trash_destination(ROOT, "/mnt/user/media/photos/a.jpg", "abc123").unwrap();
    assert!(dest.ends_with("/a.jpg"));
    assert_eq!(dest, format!("{ROOT}/{TRASH_DIR}/abc123/a.jpg"));
}

// 'gives each delete its own directory, so two files named alike never collide'
#[test]
fn gives_each_delete_its_own_directory() {
    let first = trash_destination(ROOT, "/mnt/user/media/photos/a.jpg", "abc123").unwrap();
    let second = trash_destination(ROOT, "/mnt/user/media/videos/a.jpg", "def456").unwrap();
    assert_ne!(first, second);
    assert!(first.ends_with("/a.jpg"));
    assert!(second.ends_with("/a.jpg"));
}

// 'never nests the trash inside itself'
#[test]
fn never_nests_the_trash_inside_itself() {
    let already = format!("{ROOT}/{TRASH_DIR}/abc123/a.jpg");
    let error = trash_destination(ROOT, &already, "xyz").unwrap_err();
    assert!(error.to_string().to_lowercase().contains("already in the trash"), "{error}");
}

// ---------------------------------------------------------------------------
// trash.test.js: where a restored file comes back to
// ---------------------------------------------------------------------------

const ORIGINAL: &str = "/mnt/user/media/photos/a.jpg";

// 'goes back where it came from'
#[test]
fn goes_back_where_it_came_from() {
    assert_eq!(restore_destination(ORIGINAL, false, &|_| false).unwrap(), ORIGINAL);
}

// 'does not overwrite something that took its place'
#[test]
fn does_not_overwrite_something_that_took_its_place() {
    assert_eq!(
        restore_destination(ORIGINAL, false, &|candidate| candidate == ORIGINAL).unwrap(),
        "/mnt/user/media/photos/a (restored).jpg"
    );
}

// 'keeps trying past the first taken name'
#[test]
fn keeps_trying_past_the_first_taken_name() {
    let taken = ["/mnt/user/media/photos/a.jpg", "/mnt/user/media/photos/a (restored).jpg"];
    assert_eq!(
        restore_destination(ORIGINAL, false, &|candidate| taken.contains(&candidate)).unwrap(),
        "/mnt/user/media/photos/a (restored 2).jpg"
    );
}

// ---------------------------------------------------------------------------
// trash.test.js: what ages out of the trash
// ---------------------------------------------------------------------------

const NOW: i64 = 1_700_000_000_000;

fn aging_entries() -> Vec<TrashListEntry> {
    vec![
        entry("fresh", Some(NOW - 2 * DAY_MS), 10),
        entry("old", Some(NOW - 40 * DAY_MS), 20),
        entry("edge", Some(NOW - 30 * DAY_MS), 30),
    ]
}

// 'takes everything past the age limit'
#[test]
fn takes_everything_past_the_age_limit() {
    let ids: Vec<String> = expired_entries(&aging_entries(), NOW, 30).into_iter().map(|entry| entry.id).collect();
    assert_eq!(ids, ["old", "edge"]);
}

// 'keeps everything when the limit is off'
#[test]
fn keeps_everything_when_the_limit_is_off() {
    assert_eq!(expired_entries(&aging_entries(), NOW, 0), vec![]);
}

// 'adds up what the trash is holding, so it can be shown before it is purged'
#[test]
fn adds_up_what_the_trash_is_holding() {
    assert_eq!(trash_size(&aging_entries()), 60);
}

// 'copes with an empty trash'
#[test]
fn copes_with_an_empty_trash() {
    assert_eq!(expired_entries(&[], NOW, 30), vec![]);
    assert_eq!(trash_size(&[]), 0);
}

// ---------------------------------------------------------------------------
// trash-context.test.js
// ---------------------------------------------------------------------------

// 'resolveTrashFolder' > 'accepts a configured folder'
#[test]
fn resolve_trash_folder_accepts_a_configured_folder() {
    assert_eq!(resolve_trash_folder(Some(&json!("/mnt/user/media"))), Some("/mnt/user/media".to_string()));
}

// 'resolveTrashFolder' > 'treats missing, blank, or whitespace-only as unconfigured'
#[test]
fn resolve_trash_folder_treats_missing_blank_or_whitespace_only_as_unconfigured() {
    assert_eq!(resolve_trash_folder(None), None);
    assert_eq!(resolve_trash_folder(Some(&Value::Null)), None);
    assert_eq!(resolve_trash_folder(Some(&json!(""))), None);
    assert_eq!(resolve_trash_folder(Some(&json!("   "))), None);
}

#[test]
fn resolve_trash_folder_ignores_non_strings_and_keeps_surrounding_space() {
    assert_eq!(resolve_trash_folder(Some(&json!(42))), None);
    assert_eq!(resolve_trash_folder(Some(&json!({ "folder": "/x" }))), None);
    assert_eq!(resolve_trash_folder(Some(&json!(" /mnt/user/media "))), Some(" /mnt/user/media ".to_string()));
}

// 'trashContextFor' > 'passes through an error resolving the connection, ignoring the folder'
#[test]
fn trash_context_passes_through_an_error_ignoring_the_folder() {
    let context: TrashContext<&str> =
        trash_context_for(Err("Connection unavailable".to_string()), Some("/mnt/user/media".to_string()));
    assert_eq!(context, TrashContext::Error("Connection unavailable".to_string()));
}

// 'trashContextFor' > 'signals no folder rather than erroring when the connection has none configured'
#[test]
fn trash_context_signals_no_folder() {
    assert_eq!(trash_context_for(Ok("deps"), None), TrashContext::NoFolder);
}

// 'trashContextFor' > 'roots the operation at the configured folder'
#[test]
fn trash_context_roots_the_operation_at_the_configured_folder() {
    assert_eq!(
        trash_context_for(Ok("deps"), Some("/mnt/user/media".to_string())),
        TrashContext::Ready { root: "/mnt/user/media".to_string(), deps: "deps" }
    );
}

// ---------------------------------------------------------------------------
// trash.js contract beyond the vitest suite
// ---------------------------------------------------------------------------

#[test]
fn trash_root_trims_the_root_and_appends_the_trash_folder() {
    assert_eq!(trash_root("/mnt/user/media"), "/mnt/user/media/.winraid-trash");
    assert_eq!(trash_root("/mnt/user/media//"), "/mnt/user/media/.winraid-trash");
    assert_eq!(trash_root("/"), "/.winraid-trash");
}

#[test]
fn a_path_segment_is_one_harmless_name() {
    for good in ["entry1", "a.jpg", ".hidden", "..x", "日本語", "a b", "x".repeat(255).as_str()] {
        assert!(is_path_segment(good), "{good:?}");
    }
    let too_long = "x".repeat(256);
    for bad in ["", ".", "..", "a/b", "a\\b", "../etc", "a\u{0}b", "a\nb", "a\u{7f}", too_long.as_str()] {
        assert!(!is_path_segment(bad), "{bad:?}");
    }
}

#[test]
fn entry_dir_refuses_anything_but_one_segment() {
    assert_eq!(entry_dir(ROOT, "entry1").unwrap(), format!("{ROOT}/{TRASH_DIR}/entry1"));
    for id in ["../photos", "..", ".", "", "a/b", "a\\b", "x\ny"] {
        let error = entry_dir(ROOT, id).unwrap_err();
        assert_eq!(error.to_string(), "Invalid trash entry", "{id:?}");
    }
}

#[test]
fn trash_destination_refuses_a_bad_entry_id() {
    let error = trash_destination(ROOT, "/mnt/user/media/a.jpg", "../x").unwrap_err();
    assert_eq!(error.to_string(), "Invalid trash entry");
}

#[test]
fn trash_destination_refuses_the_connection_folder_and_its_ancestors() {
    for path in ["/", ROOT, "/mnt/user/media/", "/mnt/user", "/mnt"] {
        let error = trash_destination(ROOT, path, "entry1").unwrap_err();
        assert_eq!(error.to_string(), "The connection folder itself cannot be moved to the trash", "{path}");
    }
}

#[test]
fn trash_destination_trims_a_trailing_slash_off_a_folder() {
    assert_eq!(
        trash_destination(ROOT, "/mnt/user/media/album/", "entry1").unwrap(),
        format!("{ROOT}/{TRASH_DIR}/entry1/album")
    );
}

#[test]
fn a_restored_folder_keeps_its_dots_and_an_extensionless_file_gets_a_plain_suffix() {
    let album = "/mnt/user/media/my.album";
    assert_eq!(restore_destination(album, true, &|candidate| candidate == album).unwrap(), "/mnt/user/media/my.album (restored)");
    let readme = "/mnt/user/media/README";
    assert_eq!(restore_destination(readme, false, &|candidate| candidate == readme).unwrap(), "/mnt/user/media/README (restored)");
    let archive = "/mnt/user/media/backup.tar.gz";
    assert_eq!(
        restore_destination(archive, false, &|candidate| candidate == archive).unwrap(),
        "/mnt/user/media/backup.tar (restored).gz"
    );
}

#[test]
fn restore_gives_up_when_every_candidate_is_taken() {
    let error = restore_destination(ORIGINAL, false, &|_| true).unwrap_err();
    assert_eq!(error.to_string(), "Could not find a free name to restore to");
}

#[test]
fn an_entry_without_a_deletion_time_never_expires() {
    let entries = vec![entry("unknown", None, 5), entry("old", Some(NOW - 40 * DAY_MS), 1)];
    let ids: Vec<String> = expired_entries(&entries, NOW, 1).into_iter().map(|entry| entry.id).collect();
    assert_eq!(ids, ["old"]);
}

#[test]
fn a_trash_list_entry_serialises_to_the_renderer_shape() {
    let unrecorded = TrashListEntry {
        id: "orphan".into(),
        original_path: None,
        name: "clip.mp4".into(),
        deleted_at: None,
        size: 0,
        is_dir: false,
        restorable: false,
    };
    assert_eq!(
        serde_json::to_value(&unrecorded).unwrap(),
        json!({ "id": "orphan", "originalPath": null, "name": "clip.mp4", "deletedAt": null, "size": 0, "isDir": false, "restorable": false })
    );
}
