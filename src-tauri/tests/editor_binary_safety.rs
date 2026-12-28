//! The atomic binary save must never lose the original: while the new bytes
//! are not safely in place, the old file is either still at its path or kept
//! beside it under a name the error message gives. The in-memory NAS refuses
//! a rename onto an existing file, like many SFTP servers, so every save over
//! an existing file takes the fallback path.

mod remote_common;

use std::path::Path;
use std::sync::Arc;

use remote_common::*;
use winraid_lib::editor::files::write_binary_file;
use winraid_lib::remote::session::{BatchFn, ChunkFn, ProgressFn};
use winraid_lib::remote::{DirItem, ExecOutput, FileAttrs, RemoteSession, SessionError};

const IMAGE: &str = "/mnt/user/media/photos/crop.jpg";
const OLD: &str = "the original picture";
const NEW: [u8; 5] = [0xFF, 0xD8, 0x01, 0x02, 0x03];

/// The in-memory NAS, except that a rename for which `refuse` answers true
/// fails with a plain failure.
struct FlakyNas {
    inner: Arc<FakeNas>,
    refuse: fn(&FakeNas, &str, &str) -> bool,
}

impl RemoteSession for FlakyNas {
    async fn exec(&self, command: &str) -> Result<ExecOutput, SessionError> {
        self.inner.exec(command).await
    }

    async fn exec_streamed(&self, command: &str, on_stdout: ChunkFn<'_>) -> Result<i32, SessionError> {
        self.inner.exec_streamed(command, on_stdout).await
    }

    async fn stat(&self, path: &str) -> Result<FileAttrs, SessionError> {
        self.inner.stat(path).await
    }

    async fn read_dir(&self, path: &str) -> Result<Vec<DirItem>, SessionError> {
        self.inner.read_dir(path).await
    }

    async fn read_dir_batched(&self, path: &str, on_batch: BatchFn<'_>) -> Result<(), SessionError> {
        self.inner.read_dir_batched(path, on_batch).await
    }

    async fn mkdir(&self, path: &str) -> Result<(), SessionError> {
        self.inner.mkdir(path).await
    }

    async fn rmdir(&self, path: &str) -> Result<(), SessionError> {
        self.inner.rmdir(path).await
    }

    async fn unlink(&self, path: &str) -> Result<(), SessionError> {
        self.inner.unlink(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), SessionError> {
        if (self.refuse)(&self.inner, from, to) {
            return Err(session_error(winraid_lib::remote::SessionErrorKind::Other, "rename refused"));
        }
        self.inner.rename(from, to).await
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, SessionError> {
        self.inner.read_file(path).await
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), SessionError> {
        self.inner.write_file(path, data).await
    }

    async fn set_times(&self, path: &str, atime_secs: u64, mtime_secs: u64) -> Result<(), SessionError> {
        self.inner.set_times(path, atime_secs, mtime_secs).await
    }

    async fn download(&self, remote_path: &str, local_path: &Path, on_progress: ProgressFn<'_>) -> Result<(), SessionError> {
        self.inner.download(remote_path, local_path, on_progress).await
    }
}

fn nas_with_original() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.file(IMAGE, OLD);
    nas
}

/// Where the original can be found: its own path, or a `.winraid-old-` copy.
fn copies_of_the_original(nas: &FakeNas) -> Vec<String> {
    nas.files().into_iter().filter(|path| nas.text(path).as_deref() == Some(OLD)).collect()
}

#[tokio::test]
async fn a_save_over_an_existing_file_swaps_it_through_a_copy_and_leaves_only_the_new_bytes() {
    let nas = nas_with_original();

    write_binary_file(&*nas, IMAGE, &NEW, true).await.unwrap();

    assert_eq!(nas.content(IMAGE).unwrap(), NEW);
    assert_eq!(nas.files(), [IMAGE], "no temp or aside copy is left behind");
    assert!(nas.calls_of("unlink").iter().all(|call| *call != format!("unlink {IMAGE}")), "{:?}", nas.calls());
}

#[tokio::test]
async fn the_original_is_moved_aside_before_the_new_file_takes_its_place_and_deleted_last() {
    let nas = nas_with_original();

    write_binary_file(&*nas, IMAGE, &NEW, true).await.unwrap();

    let calls = nas.calls();
    let position = |needle: &str| calls.iter().position(|call| call.contains(needle)).unwrap_or_else(|| panic!("{needle} in {calls:?}"));
    let aside = position(&format!("rename {IMAGE} -> {IMAGE}.winraid-old-"));
    let into_place = calls.iter().rposition(|call| call.starts_with("rename ") && call.ends_with(&format!(" -> {IMAGE}"))).unwrap();
    let delete_aside = position(&format!("unlink {IMAGE}.winraid-old-"));
    assert!(aside < into_place && into_place < delete_aside, "{calls:?}");
}

#[tokio::test]
async fn a_new_file_is_saved_with_one_rename_and_no_copy() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/photos");

    write_binary_file(&*nas, IMAGE, &NEW, true).await.unwrap();

    assert_eq!(nas.content(IMAGE).unwrap(), NEW);
    assert_eq!(nas.calls_of("rename").len(), 1, "{:?}", nas.calls());
    assert!(nas.calls_of("unlink").is_empty(), "{:?}", nas.calls());
}

#[tokio::test]
async fn when_the_new_file_cannot_be_moved_into_place_the_original_comes_back_and_the_real_error_is_reported() {
    // Only the move of the temp file onto a vacant path is refused.
    let flaky = FlakyNas {
        inner: nas_with_original(),
        refuse: |nas, from, to| from.contains(".winraid-tmp-") && !nas.exists(to),
    };

    let error = write_binary_file(&flaky, IMAGE, &NEW, true).await.unwrap_err();

    assert_eq!(error.to_string(), "rename refused");
    assert_eq!(flaky.inner.text(IMAGE).as_deref(), Some(OLD), "the original is back at its path");
    assert_eq!(flaky.inner.files(), [IMAGE], "no temp or aside copy is left behind");
}

#[tokio::test]
async fn when_even_putting_the_original_back_fails_it_is_kept_beside_and_the_message_says_where() {
    let flaky = FlakyNas {
        inner: nas_with_original(),
        refuse: |_, from, _| from.contains(".winraid-tmp-") || from.contains(".winraid-old-"),
    };

    let error = write_binary_file(&flaky, IMAGE, &NEW, true).await.unwrap_err().to_string();

    let kept = copies_of_the_original(&flaky.inner);
    assert_eq!(kept.len(), 1, "the original must survive somewhere: {:?}", flaky.inner.files());
    assert!(kept[0].contains(".winraid-old-"), "{kept:?}");
    assert!(error.starts_with("rename refused"), "{error}");
    assert!(error.contains(&kept[0]), "the message must say where the original is: {error}");
    assert!(flaky.inner.files().iter().all(|path| !path.contains(".winraid-tmp-")), "{:?}", flaky.inner.files());
}

#[tokio::test]
async fn when_the_original_cannot_be_moved_aside_it_stays_untouched_and_the_temp_file_goes() {
    let nas = FakeNas::new();
    nas.file(IMAGE, OLD).fail(Op::Rename, IMAGE, permission_denied());

    let error = write_binary_file(&*nas, IMAGE, &NEW, true).await.unwrap_err();

    assert_eq!(error.to_string(), "Permission denied");
    assert_eq!(nas.text(IMAGE).as_deref(), Some(OLD));
    assert_eq!(nas.files(), [IMAGE]);
}

#[tokio::test]
async fn a_copy_that_cannot_be_deleted_after_a_good_save_does_not_fail_the_save() {
    let nas = nas_with_original();
    nas.fail(Op::Unlink, "*", permission_denied());

    write_binary_file(&*nas, IMAGE, &NEW, true).await.unwrap();

    assert_eq!(nas.content(IMAGE).unwrap(), NEW);
}
