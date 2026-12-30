//! The right-click menu of an image preview: `image:context-menu`. The menu
//! popup, the clipboard and the window are behind the caller; what the menu
//! offers and what each item does are decided here.

use serde_json::Value;

use crate::config::validate_remote_path;
use crate::remote::RemoteSession;

/// What an item does when picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMenuAction {
    /// Fetch the image and put it on the clipboard as a picture.
    CopyImage,
    /// Put the remote path on the clipboard as text.
    CopyAddress,
    /// Ask the window to run its own download flow (Save dialog, then the
    /// download job) for the image; see [`download_request`].
    Download,
}

/// One entry of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMenuItem {
    /// Stable id the menu event comes back with.
    pub id: &'static str,
    pub label: &'static str,
    pub action: ImageMenuAction,
}

/// The menu for one image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMenu {
    pub connection_id: String,
    pub remote_path: String,
    /// In display order: `copy-image` / `Copy image`, then
    /// `copy-image-address` / `Copy image address`, then
    /// `download-image` / `Download...`.
    pub items: Vec<ImageMenuItem>,
}

/// The menu to pop up for `image:context-menu(connectionId, remotePath)`, or
/// `None` when nothing may be shown: `connection_id` not a non-empty string,
/// or `remote_path` failing [`crate::config::validate_remote_path`]. (The
/// command still replies `{ ok: true }` in both cases.)
pub fn image_menu_for(connection_id: &Value, remote_path: &Value) -> Option<ImageMenu> {
    let connection_id = connection_id.as_str().filter(|id| !id.is_empty())?;
    if !validate_remote_path(remote_path) {
        return None;
    }
    Some(ImageMenu {
        connection_id: connection_id.to_string(),
        remote_path: remote_path.as_str()?.to_string(),
        items: vec![
            ImageMenuItem { id: COPY_IMAGE_ID, label: "Copy image", action: ImageMenuAction::CopyImage },
            ImageMenuItem { id: COPY_ADDRESS_ID, label: "Copy image address", action: ImageMenuAction::CopyAddress },
            ImageMenuItem { id: DOWNLOAD_ID, label: "Download...", action: ImageMenuAction::Download },
        ],
    })
}

/// Ids the native menu's items carry.
pub const COPY_IMAGE_ID: &str = "copy-image";
pub const COPY_ADDRESS_ID: &str = "copy-image-address";
pub const DOWNLOAD_ID: &str = "download-image";

/// Event the window hears when [`ImageMenuAction::Download`] is picked.
pub const DOWNLOAD_REQUESTED_EVENT: &str = "image:download-requested";

/// The payload of [`DOWNLOAD_REQUESTED_EVENT`]: `{ connectionId, remotePath }`
/// of the image the menu was shown for.
pub fn download_request(menu: &ImageMenu) -> Value {
    serde_json::json!({ "connectionId": menu.connection_id, "remotePath": menu.remote_path })
}

/// The id-to-action dispatch of a menu event: the item of `menu` with that
/// id, `None` for an id the menu does not hold.
pub fn action_for_id(menu: &ImageMenu, id: &str) -> Option<ImageMenuAction> {
    menu.items.iter().find(|item| item.id == id).map(|item| item.action)
}

/// The clipboard the actions write to.
pub trait ImageClipboard {
    /// A picture, as RGBA pixels (4 bytes each, rows top to bottom).
    fn write_image(&self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String>;
    fn write_text(&self, text: &str) -> Result<(), String>;
}

/// Carries out a picked item. `session` is the connection's pooled session,
/// `None` when it could not be had. `log(level, message)` takes the levels
/// `info`, `warn` and `error`.
///
/// - [`ImageMenuAction::Download`]: nothing happens here; the caller emits
///   [`download_request`] to the window instead.
/// - [`ImageMenuAction::CopyAddress`]: the remote path goes to the clipboard
///   as text, nothing else happens (no session call, no log).
/// - [`ImageMenuAction::CopyImage`] without a session: nothing happens (no
///   clipboard write, no log). With one: the file is read whole with a single
///   `read_file` of the remote path, decoded (PNG, JPEG, WebP, GIF or BMP)
///   and written with `write_image` at its own size, then logged as `info`:
///   `Copied image to clipboard [<connection id>]: <remote path>`.
///   - Bytes that do not decode (or decode to an empty picture): `warn`
///     `Copy image: nativeImage failed to decode <remote path>`; the clipboard
///     is left alone.
///   - A failed read or a failed clipboard write: `error`
///     `Copy image failed [<connection id>] <remote path>: <message>` with
///     the session's or the clipboard's message; the clipboard is left alone.
pub async fn run_image_action<S: RemoteSession>(
    action: ImageMenuAction,
    menu: &ImageMenu,
    session: Option<&S>,
    clipboard: &dyn ImageClipboard,
    log: &dyn Fn(&str, &str),
) {
    let (connection_id, remote_path) = (&menu.connection_id, &menu.remote_path);
    match action {
        ImageMenuAction::Download => {}
        ImageMenuAction::CopyAddress => {
            if let Err(error) = clipboard.write_text(remote_path) {
                log("error", &format!("Copy image address failed [{connection_id}] {remote_path}: {error}"));
            }
        }
        ImageMenuAction::CopyImage => {
            let Some(session) = session else { return };
            let bytes = match session.read_file(remote_path).await {
                Ok(bytes) => bytes,
                Err(error) => {
                    log("error", &format!("Copy image failed [{connection_id}] {remote_path}: {}", error.message));
                    return;
                }
            };
            let picture = match image::load_from_memory(&bytes) {
                Ok(picture) if picture.width() > 0 && picture.height() > 0 => picture.to_rgba8(),
                _ => {
                    log("warn", &format!("Copy image: nativeImage failed to decode {remote_path}"));
                    return;
                }
            };
            match clipboard.write_image(picture.width(), picture.height(), picture.as_raw()) {
                Ok(()) => log("info", &format!("Copied image to clipboard [{connection_id}]: {remote_path}")),
                Err(error) => log("error", &format!("Copy image failed [{connection_id}] {remote_path}: {error}")),
            }
        }
    }
}
