//! Acceptance tests for the image preview's right-click menu
//! (`image:context-menu`): what the menu offers for which inputs, how a
//! picked item is dispatched, and what each item does against a fake NAS and
//! a fake clipboard. Showing the native popup is not tested here.

mod remote_common;

use std::io::Cursor;
use std::sync::Mutex;

use remote_common::*;
use serde_json::{json, Value};
use winraid_lib::image_menu::{
    action_for_id, download_request, image_menu_for, run_image_action, ImageClipboard, ImageMenu, ImageMenuAction, ImageMenuItem,
};

const CONNECTION: &str = "conn-1";
const PICTURE: &str = "/mnt/user/media/pics/cat.png";

// ---------------------------------------------------------------------------
// The menu
// ---------------------------------------------------------------------------

#[test]
fn the_menu_offers_copy_image_then_copy_image_address_then_download() {
    let menu = image_menu_for(&json!(CONNECTION), &json!(PICTURE)).expect("a menu");

    assert_eq!(menu.connection_id, CONNECTION);
    assert_eq!(menu.remote_path, PICTURE);
    assert_eq!(
        menu.items,
        [
            ImageMenuItem { id: "copy-image", label: "Copy image", action: ImageMenuAction::CopyImage },
            ImageMenuItem { id: "copy-image-address", label: "Copy image address", action: ImageMenuAction::CopyAddress },
            ImageMenuItem { id: "download-image", label: "Download...", action: ImageMenuAction::Download },
        ]
    );
}

#[test]
fn no_menu_is_shown_without_a_connection() {
    for connection in [Value::Null, json!(""), json!(5), json!(true), json!(["conn-1"])] {
        assert_eq!(image_menu_for(&connection, &json!(PICTURE)), None, "{connection}");
    }
}

#[test]
fn a_connection_id_is_only_checked_for_being_non_empty_text() {
    assert!(image_menu_for(&json!("  "), &json!(PICTURE)).is_some());
}

#[test]
fn no_menu_is_shown_for_a_path_that_is_not_a_safe_absolute_path() {
    for path in [Value::Null, json!(""), json!("pics/cat.png"), json!("/pics/../../etc/passwd"), json!("/a\0b"), json!(7)] {
        assert_eq!(image_menu_for(&json!(CONNECTION), &path), None, "{path}");
    }
}

#[test]
fn a_picked_menu_id_maps_to_its_action() {
    let menu = image_menu_for(&json!(CONNECTION), &json!(PICTURE)).unwrap();

    assert_eq!(action_for_id(&menu, "copy-image"), Some(ImageMenuAction::CopyImage));
    assert_eq!(action_for_id(&menu, "copy-image-address"), Some(ImageMenuAction::CopyAddress));
    assert_eq!(action_for_id(&menu, "download-image"), Some(ImageMenuAction::Download));
    for unknown in ["", "copy", "Copy image", "copy-image-address ", "delete"] {
        assert_eq!(action_for_id(&menu, unknown), None, "{unknown:?}");
    }
}

#[test]
fn a_download_pick_asks_the_window_for_the_images_connection_and_path() {
    let menu = image_menu_for(&json!(CONNECTION), &json!(PICTURE)).unwrap();

    assert_eq!(download_request(&menu), json!({ "connectionId": CONNECTION, "remotePath": PICTURE }));
}

// ---------------------------------------------------------------------------
// The actions
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeClipboard {
    images: Mutex<Vec<(u32, u32, Vec<u8>)>>,
    texts: Mutex<Vec<String>>,
    broken: Option<&'static str>,
}

impl FakeClipboard {
    fn broken(message: &'static str) -> FakeClipboard {
        FakeClipboard { broken: Some(message), ..FakeClipboard::default() }
    }

    fn images(&self) -> Vec<(u32, u32, Vec<u8>)> {
        self.images.lock().unwrap().clone()
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }
}

impl ImageClipboard for FakeClipboard {
    fn write_image(&self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
        if let Some(message) = self.broken {
            return Err(message.to_string());
        }
        self.images.lock().unwrap().push((width, height, rgba.to_vec()));
        Ok(())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        if let Some(message) = self.broken {
            return Err(message.to_string());
        }
        self.texts.lock().unwrap().push(text.to_string());
        Ok(())
    }
}

#[derive(Default)]
struct Logs(Mutex<Vec<(String, String)>>);

impl Logs {
    fn record(&self, level: &str, message: &str) {
        self.0.lock().unwrap().push((level.to_string(), message.to_string()));
    }

    fn all(&self) -> Vec<(String, String)> {
        self.0.lock().unwrap().clone()
    }
}

fn menu() -> ImageMenu {
    image_menu_for(&json!(CONNECTION), &json!(PICTURE)).unwrap()
}

/// A 2x1 PNG: one opaque red pixel and one half-transparent blue one.
fn png_two_pixels() -> (Vec<u8>, Vec<u8>) {
    let rgba = vec![255, 0, 0, 255, 0, 0, 255, 128];
    let picture = image::RgbaImage::from_raw(2, 1, rgba.clone()).expect("2x1 RGBA");
    let mut encoded = Cursor::new(Vec::new());
    picture.write_to(&mut encoded, image::ImageFormat::Png).expect("encodes");
    (encoded.into_inner(), rgba)
}

async fn run(action: ImageMenuAction, nas: Option<&FakeNas>, clipboard: &FakeClipboard) -> Vec<(String, String)> {
    let logs = Logs::default();
    run_image_action(action, &menu(), nas, clipboard, &|level: &str, message: &str| logs.record(level, message)).await;
    logs.all()
}

#[tokio::test]
async fn copy_image_address_puts_the_remote_path_on_the_clipboard_and_nothing_else_happens() {
    let nas = FakeNas::new();
    let clipboard = FakeClipboard::default();

    let logs = run(ImageMenuAction::CopyAddress, Some(&*nas), &clipboard).await;

    assert_eq!(clipboard.texts(), [PICTURE]);
    assert!(clipboard.images().is_empty());
    assert!(nas.calls().is_empty());
    assert!(logs.is_empty(), "{logs:?}");
}

#[tokio::test]
async fn copy_image_address_needs_no_connection() {
    let clipboard = FakeClipboard::default();

    run(ImageMenuAction::CopyAddress, None, &clipboard).await;

    assert_eq!(clipboard.texts(), [PICTURE]);
}

#[tokio::test]
async fn copy_image_reads_the_file_once_and_puts_its_pixels_on_the_clipboard() {
    let (encoded, rgba) = png_two_pixels();
    let nas = FakeNas::new();
    nas.file(PICTURE, &encoded);
    let clipboard = FakeClipboard::default();

    let logs = run(ImageMenuAction::CopyImage, Some(&*nas), &clipboard).await;

    assert_eq!(clipboard.images(), [(2, 1, rgba)]);
    assert!(clipboard.texts().is_empty());
    assert_eq!(nas.calls(), [format!("read_file {PICTURE}")]);
    assert_eq!(logs, [("info".to_string(), format!("Copied image to clipboard [{CONNECTION}]: {PICTURE}"))]);
}

#[tokio::test]
async fn copy_image_of_something_that_is_not_a_picture_warns_and_leaves_the_clipboard_alone() {
    for content in [&b"this is not an image"[..], &b""[..], &b"\x89PNG\r\n\x1a\n truncated"[..]] {
        let nas = FakeNas::new();
        nas.file(PICTURE, content);
        let clipboard = FakeClipboard::default();

        let logs = run(ImageMenuAction::CopyImage, Some(&*nas), &clipboard).await;

        assert_eq!(logs, [("warn".to_string(), format!("Copy image: nativeImage failed to decode {PICTURE}"))]);
        assert!(clipboard.images().is_empty() && clipboard.texts().is_empty());
    }
}

#[tokio::test]
async fn copy_image_of_a_missing_file_logs_the_servers_message_and_leaves_the_clipboard_alone() {
    let nas = FakeNas::new();
    nas.dir("/mnt/user/media/pics");
    let clipboard = FakeClipboard::default();

    let logs = run(ImageMenuAction::CopyImage, Some(&*nas), &clipboard).await;

    assert_eq!(logs, [("error".to_string(), format!("Copy image failed [{CONNECTION}] {PICTURE}: No such file"))]);
    assert!(clipboard.images().is_empty());
}

#[tokio::test]
async fn copy_image_of_a_file_that_cannot_be_read_logs_the_servers_message() {
    let (encoded, _) = png_two_pixels();
    let nas = FakeNas::new();
    nas.file(PICTURE, &encoded).fail(Op::ReadFile, PICTURE, permission_denied());
    let clipboard = FakeClipboard::default();

    let logs = run(ImageMenuAction::CopyImage, Some(&*nas), &clipboard).await;

    assert_eq!(logs, [("error".to_string(), format!("Copy image failed [{CONNECTION}] {PICTURE}: Permission denied"))]);
    assert!(clipboard.images().is_empty());
}

#[tokio::test]
async fn a_clipboard_that_refuses_the_picture_is_logged_as_a_failure() {
    let (encoded, _) = png_two_pixels();
    let nas = FakeNas::new();
    nas.file(PICTURE, &encoded);
    let clipboard = FakeClipboard::broken("Clipboard is locked by another program");

    let logs = run(ImageMenuAction::CopyImage, Some(&*nas), &clipboard).await;

    assert_eq!(
        logs,
        [("error".to_string(), format!("Copy image failed [{CONNECTION}] {PICTURE}: Clipboard is locked by another program"))]
    );
}

#[tokio::test]
async fn copy_image_without_a_connection_does_nothing_at_all() {
    let clipboard = FakeClipboard::default();

    let logs = run(ImageMenuAction::CopyImage, None, &clipboard).await;

    assert!(logs.is_empty(), "{logs:?}");
    assert!(clipboard.images().is_empty() && clipboard.texts().is_empty());
}
