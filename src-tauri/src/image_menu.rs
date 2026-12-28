//! The right-click menu of an image preview: `image:context-menu` and the
//! `popupImageContextMenu` of `electron/main.js`. The menu popup and the
//! clipboard are behind the caller; what the menu offers and what each item
//! does are decided here.

use serde_json::Value;

use crate::remote::RemoteSession;

/// What an item does when picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMenuAction {
    /// Fetch the image and put it on the clipboard as a picture.
    CopyImage,
    /// Put the remote path on the clipboard as text.
    CopyAddress,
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
    /// `copy-image-address` / `Copy image address`.
    pub items: Vec<ImageMenuItem>,
}

/// The menu to pop up for `image:context-menu(connectionId, remotePath)`, or
/// `None` when nothing may be shown: `connection_id` not a non-empty string,
/// or `remote_path` failing [`crate::config::validate_remote_path`]. (The
/// command still replies `{ ok: true }` in both cases.)
pub fn image_menu_for(connection_id: &Value, remote_path: &Value) -> Option<ImageMenu> {
    let _ = (connection_id, remote_path);
    todo!("image_menu::image_menu_for")
}

/// The id-to-action dispatch of a menu event: the item of `menu` with that
/// id, `None` for an id the menu does not hold.
pub fn action_for_id(menu: &ImageMenu, id: &str) -> Option<ImageMenuAction> {
    let _ = (menu, id);
    todo!("image_menu::action_for_id")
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
    let _ = (action, menu, session, clipboard, log);
    todo!("image_menu::run_image_action")
}
