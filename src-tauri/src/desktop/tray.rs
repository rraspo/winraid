//! Tray icon, tray flyout and main-window lifecycle decisions, as pure data
//! with no Tauri types, mirroring `electron/tray-events.js`, the `tray:*` and
//! `window:close` handlers, `positionTrayFlyout`, the main window's `close`
//! handler and the `second-instance` handler in `electron/main.js`.
//!
//! The tray has no context menu: the flyout (a small frameless window that
//! renders the renderer's `#tray` view) replaced it, and both clicks open it.

use serde_json::Value;

/// Tooltip of the tray icon.
pub const TRAY_TOOLTIP: &str = "WinRaid";

/// Size of the flyout window, in logical pixels.
pub const FLYOUT_WIDTH: i32 = 330;
pub const FLYOUT_HEIGHT: i32 = 300;

/// The argument the autostart entry launches the app with. A launch carrying
/// it starts hidden in the tray instead of showing the main window.
pub const START_HIDDEN_ARG: &str = "--minimized";

/// A gesture on the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayGesture {
    Click,
    RightClick,
    DoubleClick,
}

/// Every gesture the tray icon listens for.
pub const TRAY_GESTURES: &[TrayGesture] = &[TrayGesture::Click, TrayGesture::RightClick, TrayGesture::DoubleClick];

/// What a gesture leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show the flyout ([`flyout_reveal`]).
    ShowFlyout,
    /// Show and focus the main window.
    ShowMain,
}

/// Mirrors `wireTrayEvents`: left click and right click open the flyout
/// (the flyout is the menu); double click raises the main window.
pub fn tray_action(gesture: TrayGesture) -> TrayAction {
    match gesture {
        TrayGesture::Click | TrayGesture::RightClick => TrayAction::ShowFlyout,
        TrayGesture::DoubleClick => TrayAction::ShowMain,
    }
}

/// A step the shell performs on its windows.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEffect {
    RestoreMain,
    ShowMain,
    FocusMain,
    HideMain,
    PositionFlyout,
    ShowFlyout,
    FocusFlyout,
    HideFlyout,
    /// Emit `channel` with `payload` to the main window only.
    EmitToMain { channel: String, payload: Value },
    /// Emit `channel` with `payload` to the flyout only.
    EmitToFlyout { channel: String, payload: Value },
    /// Record that a real quit is in progress, so the main window's close is
    /// let through instead of hiding to the tray.
    MarkQuitting,
    Quit,
}

/// A `tray:*` command from the flyout.
#[derive(Debug, Clone, PartialEq)]
pub enum TrayCommand {
    /// `tray:open-flyout`.
    OpenFlyout,
    /// `tray:show-main`.
    ShowMain,
    /// `tray:open-connection` with the connection id argument, passed on
    /// untouched.
    OpenConnection(Value),
    /// `tray:quit`.
    Quit,
}

/// The effects of a `tray:*` command, in order (every command then answers
/// `{ ok: true }`):
///
/// - `OpenFlyout`: [`flyout_reveal`] for an already-created flyout.
/// - `ShowMain`: show main, focus main, hide flyout.
/// - `OpenConnection(id)`: show main, focus main, hide flyout, then emit
///   `tray:open-connection` with `id` to the main window.
/// - `Quit`: mark quitting, then quit.
pub fn tray_command_effects(command: &TrayCommand) -> Vec<WindowEffect> {
    match command {
        TrayCommand::OpenFlyout => flyout_reveal(true),
        TrayCommand::ShowMain => vec![WindowEffect::ShowMain, WindowEffect::FocusMain, WindowEffect::HideFlyout],
        TrayCommand::OpenConnection(id) => vec![
            WindowEffect::ShowMain,
            WindowEffect::FocusMain,
            WindowEffect::HideFlyout,
            WindowEffect::EmitToMain { channel: "tray:open-connection".to_string(), payload: id.clone() },
        ],
        TrayCommand::Quit => vec![WindowEffect::MarkQuitting, WindowEffect::Quit],
    }
}

/// Revealing the flyout (`showTrayFlyout`'s `reveal`): position it, show it,
/// focus it, and, when it had been opened before (`is_reopen`), emit
/// `tray:opened` (payload null) to it so it refreshes state that changed
/// while hidden. A first open waits for the flyout's first paint before
/// these effects run; that wait is the shell's job.
pub fn flyout_reveal(is_reopen: bool) -> Vec<WindowEffect> {
    let mut effects = vec![WindowEffect::PositionFlyout, WindowEffect::ShowFlyout, WindowEffect::FocusFlyout];
    if is_reopen {
        effects.push(WindowEffect::EmitToFlyout { channel: "tray:opened".to_string(), payload: Value::Null });
    }
    effects
}

/// What happens to the main window when it is asked to close (the OS close
/// button or `window:close`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Cancel the close and hide the window: the app keeps running in the tray.
    HideToTray,
    /// Let the window close (a real quit is in progress).
    Close,
}

/// Mirrors the main window's `close` handler: hide to the tray unless a real
/// quit is in progress.
pub fn on_close_requested(is_quitting: bool) -> CloseDecision {
    if is_quitting {
        CloseDecision::Close
    } else {
        CloseDecision::HideToTray
    }
}

/// Mirrors the `second-instance` handler: a second launch focuses the
/// running window: restore it first when minimized, then show and focus it.
/// The second process itself exits without opening a window.
pub fn second_instance_effects(main_minimized: bool) -> Vec<WindowEffect> {
    let mut effects = Vec::with_capacity(3);
    if main_minimized {
        effects.push(WindowEffect::RestoreMain);
    }
    effects.push(WindowEffect::ShowMain);
    effects.push(WindowEffect::FocusMain);
    effects
}

/// Whether a launch with these command-line arguments (program name
/// excluded) starts hidden in the tray: true when any argument equals
/// [`START_HIDDEN_ARG`]. A normal launch shows the main window.
pub fn starts_hidden(args: &[String]) -> bool {
    args.iter().any(|arg| arg == START_HIDDEN_ARG)
}

/// A rectangle in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Mirrors `positionTrayFlyout`: where the flyout of size `flyout`
/// (only its width and height are read) goes for a tray icon at `tray` on a
/// display whose work area is `work_area`.
///
/// - Centred horizontally on the icon (`round(tray.x + tray.width / 2 -
///   width / 2)`, halves rounding up), its bottom edge on the icon's top
///   edge (`tray.y - height`).
/// - If that puts it above the work area, it goes just below the icon
///   instead (`tray.y + tray.height`).
/// - Then clamped into the work area on each axis exactly as
///   `min(max(v, area.start), area.start + area.size - size)`, so a flyout
///   larger than the work area ends up at `area.start + area.size - size`.
/// - The result keeps the flyout's width and height.
pub fn position_flyout(tray: Rect, flyout: Rect, work_area: Rect) -> Rect {
    let centre = f64::from(tray.x) + f64::from(tray.width) / 2.0 - f64::from(flyout.width) / 2.0;
    // Math.round: halves go up, towards positive infinity.
    let x = (centre + 0.5).floor() as i32;
    let mut y = tray.y - flyout.height;
    if y < work_area.y {
        y = tray.y + tray.height;
    }
    let clamp = |value: i32, start: i32, size: i32, own: i32| value.max(start).min(start + size - own);
    Rect {
        x: clamp(x, work_area.x, work_area.width, flyout.width),
        y: clamp(y, work_area.y, work_area.height, flyout.height),
        width: flyout.width,
        height: flyout.height,
    }
}
