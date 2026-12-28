//! Acceptance tests for `remote:checkout`: the remote folder structure is
//! recreated as local folders (never files), under the local root with the
//! connection's root folder stripped off. Local folders are made for real in a
//! temp dir.

mod remote_common;

use std::path::{Path, PathBuf};

use remote_common::*;
use winraid_lib::editor::checkout::remote_checkout;

const BASE: &str = "/mnt/user/media";

fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths
}

fn photo_library() -> std::sync::Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/Photos/2024/Jan").dir("/mnt/user/media/Photos/2024/Feb");
    nas.dir("/mnt/user/media/Photos/2025").dir("/mnt/user/media/Photos/.thumbs");
    nas.file("/mnt/user/media/Photos/cover.jpg", "jpeg").file("/mnt/user/media/Photos/2024/Jan/a.jpg", "jpeg");
    nas
}

fn nested_chain(nas: &FakeNas, root: &str, levels: usize) {
    let mut path = root.to_string();
    for _ in 0..levels {
        path.push_str("/sub");
    }
    nas.dir(&path);
}

#[tokio::test]
async fn recreates_the_folders_under_the_local_root_without_the_connection_root() {
    let nas = photo_library();
    let temp = tempfile::tempdir().unwrap();
    let local_root = temp.path().join("checkout");

    let created = remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", &local_root).await.unwrap();

    let photos = local_root.join("Photos");
    assert_eq!(created[0], photos, "the checkout's own folder comes first");
    assert_eq!(
        sorted(created.clone()),
        sorted(vec![
            photos.clone(),
            photos.join("2024"),
            photos.join("2024").join("Jan"),
            photos.join("2024").join("Feb"),
            photos.join("2025"),
        ])
    );
    for folder in &created {
        assert!(folder.is_dir(), "{} was reported but not made", folder.display());
    }
}

#[tokio::test]
async fn a_parent_is_always_listed_before_its_children() {
    let nas = photo_library();
    let temp = tempfile::tempdir().unwrap();

    let created = remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", temp.path()).await.unwrap();

    for (index, folder) in created.iter().enumerate() {
        if let Some(parent) = folder.parent().filter(|parent| created.contains(&parent.to_path_buf())) {
            let parent_index = created.iter().position(|other| other == parent).unwrap();
            assert!(parent_index < index, "{} before {}", folder.display(), parent.display());
        }
    }
}

#[tokio::test]
async fn files_and_dot_folders_are_not_created() {
    let nas = photo_library();
    let temp = tempfile::tempdir().unwrap();

    remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", temp.path()).await.unwrap();

    let photos = temp.path().join("Photos");
    assert!(!photos.join("cover.jpg").exists());
    assert!(!photos.join("2024").join("Jan").join("a.jpg").exists());
    assert!(!photos.join(".thumbs").exists());
    assert!(!nas.calls().contains(&"readdir /mnt/user/media/Photos/.thumbs".to_string()));
}

#[tokio::test]
async fn a_trailing_slash_on_the_connection_root_changes_nothing() {
    let nas = photo_library();
    let temp = tempfile::tempdir().unwrap();

    let created = remote_checkout(&*nas, "/mnt/user/media/", "/mnt/user/media/Photos/2025", temp.path()).await.unwrap();

    assert_eq!(created, [temp.path().join("Photos").join("2025")]);
}

#[tokio::test]
async fn checking_out_the_connection_root_itself_lands_in_the_local_root() {
    let nas = photo_library();
    let temp = tempfile::tempdir().unwrap();
    let local_root = temp.path().join("everything");

    let created = remote_checkout(&*nas, BASE, BASE, &local_root).await.unwrap();

    assert_eq!(created[0], local_root);
    assert!(local_root.join("Photos").join("2024").is_dir());
}

#[tokio::test]
async fn a_folder_outside_the_connection_root_keeps_its_whole_path_under_the_local_root() {
    let nas = FakeNas::new();
    nas.dir("/srv/docs/Reports");
    let temp = tempfile::tempdir().unwrap();

    let created = remote_checkout(&*nas, BASE, "/srv/docs", temp.path()).await.unwrap();

    assert_eq!(sorted(created), sorted(vec![temp.path().join("srv").join("docs"), temp.path().join("srv").join("docs").join("Reports")]));
}

#[tokio::test]
async fn a_connection_without_a_root_strips_only_the_leading_slash() {
    let nas = FakeNas::new();
    nas.dir("/Photos/2024");
    let temp = tempfile::tempdir().unwrap();

    let created = remote_checkout(&*nas, "", "/Photos", temp.path()).await.unwrap();

    assert_eq!(sorted(created), sorted(vec![temp.path().join("Photos"), temp.path().join("Photos").join("2024")]));
}

#[tokio::test]
async fn a_remote_folder_name_that_could_climb_out_of_the_local_root_is_refused_and_nothing_is_made() {
    for remote_path in ["/mnt/user/media/C:evil", "/mnt/user/media/..\\..\\evil", "/mnt/user/media/a\\b"] {
        let nas = FakeNas::new();
        nas.dir(remote_path);
        let temp = tempfile::tempdir().unwrap();
        let local_root = temp.path().join("checkout");

        let error = remote_checkout(&*nas, BASE, remote_path, &local_root).await.unwrap_err();

        assert_eq!(error.to_string(), "Invalid local path", "{remote_path}");
        assert!(!local_root.exists(), "{remote_path}: the local root was created anyway");
        assert!(nas.calls().is_empty(), "{remote_path}: {:?}", nas.calls());
    }
}

#[tokio::test]
async fn sub_folders_with_unsafe_names_are_skipped_not_followed() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/Photos/C:evil").dir("/mnt/user/media/Photos/fine");
    let temp = tempfile::tempdir().unwrap();
    let local_root = temp.path().join("box").join("checkout");

    let created = remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", &local_root).await.unwrap();

    assert_eq!(created, [local_root.join("Photos"), local_root.join("Photos").join("fine")]);
    let beside: Vec<_> = std::fs::read_dir(temp.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(beside, ["box"]);
}

#[tokio::test]
async fn a_remote_path_that_is_not_safe_is_refused_before_touching_anything() {
    for remote_path in ["Photos", "/mnt/user/media/../../etc", "", "/a\0b"] {
        let nas = FakeNas::new();
        let temp = tempfile::tempdir().unwrap();
        let local_root = temp.path().join("checkout");

        let error = remote_checkout(&*nas, BASE, remote_path, &local_root).await.unwrap_err();

        assert_eq!(error.to_string(), "Invalid remote path", "{remote_path:?}");
        assert!(!local_root.exists(), "{remote_path:?}");
        assert!(nas.calls().is_empty(), "{remote_path:?}");
    }
}

#[tokio::test]
async fn an_empty_local_root_is_refused() {
    let nas = photo_library();

    let error = remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", Path::new("")).await.unwrap_err();

    assert_eq!(error.to_string(), "Invalid local folder");
    assert!(nas.calls().is_empty());
}

#[tokio::test]
async fn a_tree_deeper_than_fifty_levels_is_refused() {
    let nas = FakeNas::new();
    nested_chain(&nas, "/mnt/user/media/Deep", 52);
    let temp = tempfile::tempdir().unwrap();

    let error = remote_checkout(&*nas, BASE, "/mnt/user/media/Deep", temp.path()).await.unwrap_err();

    assert_eq!(error.to_string(), "Directory tree too deep (max 50 levels)");
}

#[tokio::test]
async fn a_folder_that_cannot_be_read_fails_with_the_servers_message_and_the_folders_made_so_far_stay() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/Photos/a").dir("/mnt/user/media/Photos/b");
    nas.fail(Op::ReadDir, "/mnt/user/media/Photos/b", permission_denied());
    let temp = tempfile::tempdir().unwrap();

    let error = remote_checkout(&*nas, BASE, "/mnt/user/media/Photos", temp.path()).await.unwrap_err();

    assert_eq!(error.to_string(), "Permission denied");
    assert!(temp.path().join("Photos").is_dir());
    assert!(temp.path().join("Photos").join("a").is_dir());
}

#[tokio::test]
async fn a_remote_folder_that_does_not_exist_fails_with_the_servers_message() {
    let nas = FakeNas::new();
    let temp = tempfile::tempdir().unwrap();

    let error = remote_checkout(&*nas, BASE, "/mnt/user/media/Gone", temp.path()).await.unwrap_err();

    assert_eq!(error.to_string(), "No such file");
}
