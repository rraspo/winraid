//! Acceptance tests for the editors' file access: reading a text file
//! (`remote:read-file`, with the size cap `electron/readFileSizeLimit.test.js`
//! describes), saving text (`remote:write-file`) and saving bytes, plain or
//! through a temp file (`remote:write-file-binary`). End state on the fake
//! NAS, plus the exact session calls where the order is the contract.

mod remote_common;

use remote_common::*;
use winraid_lib::editor::files::{read_text_file, write_binary_file, write_text_file, MAX_READ_BYTES, MAX_WRITE_BYTES};

const FILE: &str = "/mnt/user/media/notes/todo.txt";
const MIB: u64 = 1024 * 1024;

fn error_text<T: std::fmt::Debug>(result: Result<T, winraid_lib::remote::RemoteError>) -> String {
    result.expect_err("expected a failure").to_string()
}

// ---------------------------------------------------------------------------
// remote:read-file
// ---------------------------------------------------------------------------

#[test]
fn the_caps_are_50_and_100_mebibytes() {
    assert_eq!(MAX_READ_BYTES, 50 * MIB);
    assert_eq!(MAX_WRITE_BYTES, 100 * 1024 * 1024);
}

#[tokio::test]
async fn reads_a_text_file_after_checking_its_size() {
    let nas = FakeNas::new();
    nas.file(FILE, "caf\u{e9} \u{20ac} todo\nsecond line");

    let content = read_text_file(&*nas, FILE).await.unwrap();

    assert_eq!(content, "caf\u{e9} \u{20ac} todo\nsecond line");
    assert_eq!(nas.calls(), [format!("stat {FILE}"), format!("read_file {FILE}")]);
}

#[tokio::test]
async fn an_empty_file_reads_as_empty_text() {
    let nas = FakeNas::new();
    nas.file(FILE, "");
    assert_eq!(read_text_file(&*nas, FILE).await.unwrap(), "");
}

#[tokio::test]
async fn invalid_utf8_is_replaced_not_refused() {
    let nas = FakeNas::new();
    nas.file(FILE, b"a\xFFb");
    assert_eq!(read_text_file(&*nas, FILE).await.unwrap(), "a\u{FFFD}b");
}

#[tokio::test]
async fn a_file_of_exactly_the_cap_is_read() {
    let nas = FakeNas::new();
    nas.file_sized(FILE, MAX_READ_BYTES, 1);

    read_text_file(&*nas, FILE).await.expect("50 MiB opens");

    assert_eq!(nas.calls_of("read_file").len(), 1);
}

#[tokio::test]
async fn a_file_over_the_cap_is_refused_without_being_read() {
    let nas = FakeNas::new();
    nas.file_sized(FILE, 100 * MIB, 1);

    let message = error_text(read_text_file(&*nas, FILE).await);

    assert_eq!(message, "File too large for editor (100 MB, max 50 MB)");
    assert!(nas.calls_of("read_file").is_empty(), "{:?}", nas.calls());
}

#[tokio::test]
async fn the_size_in_the_message_is_rounded_to_the_nearest_mebibyte_with_halves_up() {
    let message_for = |size: u64| {
        let nas = FakeNas::new();
        nas.file_sized(FILE, size, 1);
        async move { error_text(read_text_file(&*nas, FILE).await) }
    };

    // One byte over the cap still rounds to the cap itself.
    assert_eq!(message_for(MAX_READ_BYTES + 1).await, "File too large for editor (50 MB, max 50 MB)");
    // 51.4 MiB rounds down, 75.5 MiB up.
    assert_eq!(message_for(51 * MIB + 400 * 1024).await, "File too large for editor (51 MB, max 50 MB)");
    assert_eq!(message_for(75 * MIB + 512 * 1024).await, "File too large for editor (76 MB, max 50 MB)");
}

#[tokio::test]
async fn a_missing_file_fails_with_the_servers_message_and_is_not_read() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/notes");

    assert_eq!(error_text(read_text_file(&*nas, FILE).await), "No such file");
    assert!(nas.calls_of("read_file").is_empty());
}

#[tokio::test]
async fn a_file_that_cannot_be_read_fails_with_the_servers_message() {
    let nas = FakeNas::new();
    nas.file(FILE, "secret").fail(Op::ReadFile, FILE, permission_denied());
    assert_eq!(error_text(read_text_file(&*nas, FILE).await), "Permission denied");

    let nas = FakeNas::new();
    nas.file(FILE, "secret").fail(Op::Stat, FILE, permission_denied());
    assert_eq!(error_text(read_text_file(&*nas, FILE).await), "Permission denied");
}

#[tokio::test]
async fn read_refuses_a_path_that_is_not_a_safe_absolute_path_before_touching_the_nas() {
    for path in ["notes/todo.txt", "/mnt/../etc/passwd", "/mnt/user/..", "", "/a\0b"] {
        let nas = FakeNas::new();
        nas.file("/etc/passwd", "root");

        assert_eq!(error_text(read_text_file(&*nas, path).await), "Invalid remote path", "{path:?}");
        assert!(nas.calls().is_empty(), "{path:?}: {:?}", nas.calls());
    }
}

// ---------------------------------------------------------------------------
// remote:write-file
// ---------------------------------------------------------------------------

#[tokio::test]
async fn saves_new_text_into_an_existing_folder_in_one_write() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/notes");

    write_text_file(&*nas, FILE, "buy milk\n").await.unwrap();

    assert_eq!(nas.text(FILE).as_deref(), Some("buy milk\n"));
    assert_eq!(nas.calls(), [format!("write_file {FILE}")], "no temp file, no stat, no rename");
}

#[tokio::test]
async fn saving_replaces_the_whole_old_content_and_leaves_no_other_file() {
    let nas = FakeNas::new();
    nas.file(FILE, "a much longer previous version of the file");

    write_text_file(&*nas, FILE, "short").await.unwrap();

    assert_eq!(nas.text(FILE).as_deref(), Some("short"));
    assert_eq!(nas.files(), [FILE]);
}

#[tokio::test]
async fn text_is_saved_as_utf8() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/notes");

    write_text_file(&*nas, FILE, "\u{f1}and\u{fa} \u{20ac}").await.unwrap();

    assert_eq!(nas.content(FILE).unwrap(), "\u{f1}and\u{fa} \u{20ac}".as_bytes());
}

#[tokio::test]
async fn saving_empty_text_empties_the_file() {
    let nas = FakeNas::new();
    nas.file(FILE, "something");

    write_text_file(&*nas, FILE, "").await.unwrap();

    assert_eq!(nas.content(FILE).unwrap(), b"");
}

#[tokio::test]
async fn saving_into_a_folder_that_does_not_exist_fails_and_creates_nothing() {
    let nas = FakeNas::new();
    let before = nas.paths();

    assert_eq!(error_text(write_text_file(&*nas, FILE, "x").await), "No such file");
    assert_eq!(nas.paths(), before);
}

#[tokio::test]
async fn a_refused_save_fails_with_the_servers_message_and_keeps_the_old_content() {
    let nas = FakeNas::new();
    nas.file(FILE, "old").fail(Op::WriteFile, FILE, permission_denied());

    assert_eq!(error_text(write_text_file(&*nas, FILE, "new").await), "Permission denied");
    assert_eq!(nas.text(FILE).as_deref(), Some("old"));
}

#[tokio::test]
async fn write_refuses_a_path_that_is_not_a_safe_absolute_path_before_touching_the_nas() {
    for path in ["todo.txt", "/mnt/user/../etc/cron.d/x", "", "/a\0b"] {
        let nas = FakeNas::new();

        assert_eq!(error_text(write_text_file(&*nas, path, "x").await), "Invalid remote path", "{path:?}");
        assert!(nas.calls().is_empty(), "{path:?}");
    }
}

// ---------------------------------------------------------------------------
// remote:write-file-binary
// ---------------------------------------------------------------------------

const IMAGE: &str = "/mnt/user/media/photos/crop.jpg";
const BYTES: [u8; 6] = [0xFF, 0xD8, 0x00, 0x7F, 0x80, 0xFF];

/// The temp file the first call of an atomic save wrote, checked against the
/// naming rule: `<path>.winraid-tmp-<process id>-<unix ms>`.
fn temp_name_used(nas: &FakeNas, target: &str) -> String {
    let writes = nas.calls_of("write_file");
    assert!(!writes.is_empty(), "nothing was written: {:?}", nas.calls());
    let written = writes[0]["write_file ".len()..].to_string();
    let suffix = written
        .strip_prefix(&format!("{target}.winraid-tmp-"))
        .unwrap_or_else(|| panic!("{written} is not {target}.winraid-tmp-<pid>-<ms>"));
    let (pid, millis) = suffix.split_once('-').unwrap_or_else(|| panic!("no timestamp in {written}"));
    assert_eq!(pid, std::process::id().to_string(), "{written}");
    let millis: u128 = millis.parse().unwrap_or_else(|_| panic!("timestamp is not a number: {written}"));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
    assert!(millis <= now && now - millis < 600_000, "timestamp {millis} is not a recent unix time in ms ({now})");
    written
}

#[tokio::test]
async fn a_plain_binary_save_is_one_write_to_the_target() {
    let nas = FakeNas::new();
    nas.file(IMAGE, "old");

    write_binary_file(&*nas, IMAGE, &BYTES, false).await.unwrap();

    assert_eq!(nas.content(IMAGE).unwrap(), BYTES);
    assert_eq!(nas.calls(), [format!("write_file {IMAGE}")]);
}

#[tokio::test]
async fn an_empty_payload_is_refused_before_touching_the_nas() {
    let nas = FakeNas::new();
    nas.file(IMAGE, "old");

    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &[], false).await), "Empty payload");
    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &[], true).await), "Empty payload");
    assert!(nas.calls().is_empty());
    assert_eq!(nas.text(IMAGE).as_deref(), Some("old"));
}

#[tokio::test]
async fn the_path_is_checked_before_the_payload() {
    let nas = FakeNas::new();

    assert_eq!(error_text(write_binary_file(&*nas, "relative.jpg", &[], false).await), "Invalid remote path");
    assert_eq!(error_text(write_binary_file(&*nas, "/a/../b.jpg", &BYTES, true).await), "Invalid remote path");
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn a_payload_of_exactly_100_mib_is_saved() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/photos");
    let payload = vec![7u8; MAX_WRITE_BYTES];

    write_binary_file(&*nas, IMAGE, &payload, false).await.unwrap();

    assert_eq!(nas.content(IMAGE).unwrap().len(), MAX_WRITE_BYTES);
}

#[tokio::test]
async fn a_payload_over_100_mib_is_refused_before_touching_the_nas() {
    let nas = FakeNas::new();
    nas.file(IMAGE, "old");
    let payload = vec![7u8; MAX_WRITE_BYTES + 1];

    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &payload, false).await), "Payload too large (max 100 MB)");
    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &payload, true).await), "Payload too large (max 100 MB)");
    assert!(nas.calls().is_empty());
    assert_eq!(nas.text(IMAGE).as_deref(), Some("old"));
}

#[tokio::test]
async fn a_plain_binary_save_into_a_missing_folder_fails_and_creates_nothing() {
    let nas = FakeNas::new();
    let before = nas.paths();

    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &BYTES, false).await), "No such file");
    assert_eq!(nas.paths(), before);
}

#[tokio::test]
async fn an_atomic_save_of_a_new_file_writes_a_temp_file_and_renames_it_into_place() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/photos");

    write_binary_file(&*nas, IMAGE, &BYTES, true).await.unwrap();

    let temp = temp_name_used(&nas, IMAGE);
    assert_eq!(nas.calls(), [format!("write_file {temp}"), format!("rename {temp} -> {IMAGE}")]);
    assert_eq!(nas.content(IMAGE).unwrap(), BYTES);
    assert_eq!(nas.files(), [IMAGE], "no temp file is left behind");
}

#[tokio::test]
async fn an_atomic_save_over_an_existing_file_moves_the_original_aside_until_the_new_file_is_in_place() {
    // The fake, like many servers, refuses a rename onto an existing file. The
    // original is never deleted while the new bytes exist only as the temp file.
    let nas = FakeNas::new();
    nas.file(IMAGE, "old picture");

    write_binary_file(&*nas, IMAGE, &BYTES, true).await.unwrap();

    let calls = nas.calls();
    assert!(calls.iter().all(|call| *call != format!("unlink {IMAGE}")), "{calls:?}");
    let aside = calls.iter().position(|call| call.starts_with(&format!("rename {IMAGE} -> {IMAGE}.winraid-old-"))).expect("original moved aside");
    let into_place = calls.iter().rposition(|call| call.starts_with("rename ") && call.ends_with(&format!(" -> {IMAGE}"))).unwrap();
    let delete_aside = calls.iter().position(|call| call.starts_with(&format!("unlink {IMAGE}.winraid-old-"))).expect("aside copy deleted");
    assert!(aside < into_place && into_place < delete_aside, "{calls:?}");
    assert_eq!(nas.content(IMAGE).unwrap(), BYTES);
    assert_eq!(nas.files(), [IMAGE]);
}

#[tokio::test]
async fn an_atomic_save_whose_temp_write_fails_reports_it_cleans_up_and_keeps_the_old_file() {
    let nas = FakeNas::new();
    nas.file(IMAGE, "old picture").fail(Op::WriteFile, "*", permission_denied());

    let message = error_text(write_binary_file(&*nas, IMAGE, &BYTES, true).await);

    assert_eq!(message, "Permission denied");
    let temp = temp_name_used(&nas, IMAGE);
    assert_eq!(nas.calls_of("unlink"), [format!("unlink {temp}")], "the temp file is removed");
    assert!(nas.calls_of("rename").is_empty());
    assert_eq!(nas.text(IMAGE).as_deref(), Some("old picture"));
    assert_eq!(nas.files(), [IMAGE]);
}

#[tokio::test]
async fn an_atomic_save_that_cannot_replace_the_old_file_reports_it_and_leaves_it_untouched() {
    let nas = FakeNas::new();
    // Moving the original aside is refused, so it must not be touched at all.
    nas.file(IMAGE, "old picture").fail(Op::Rename, IMAGE, permission_denied());

    let message = error_text(write_binary_file(&*nas, IMAGE, &BYTES, true).await);

    assert_eq!(message, "Permission denied");
    let temp = temp_name_used(&nas, IMAGE);
    assert_eq!(nas.calls_of("unlink"), [format!("unlink {temp}")], "only the temp file is removed");
    assert_eq!(nas.text(IMAGE).as_deref(), Some("old picture"));
    assert_eq!(nas.files(), [IMAGE], "no temp file is left behind");
}

#[tokio::test]
async fn an_atomic_save_into_a_missing_folder_fails_and_creates_nothing() {
    let nas = FakeNas::new();
    let before = nas.paths();

    assert_eq!(error_text(write_binary_file(&*nas, IMAGE, &BYTES, true).await), "No such file");
    assert_eq!(nas.paths(), before);
}

#[tokio::test]
async fn an_atomic_save_whose_renames_fail_for_a_new_file_leaves_no_temp_file_and_no_target() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/photos").fail(Op::Rename, "*", failure());

    assert!(write_binary_file(&*nas, IMAGE, &BYTES, true).await.is_err());

    assert!(!nas.exists(IMAGE));
    assert!(nas.files().is_empty(), "{:?}", nas.files());
}
