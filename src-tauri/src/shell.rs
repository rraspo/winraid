//! The Tauri side of the desktop integration: the shared log, activity feed
//! and window state, the main window, tray flyout and What's New windows,
//! the tray icon, notifications, and the launch-time steps (autostart
//! carry-over, What's New). The decisions themselves live in
//! [`crate::desktop`]; this module only carries them out.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, Runtime, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::{NotificationExt, PermissionState};

use crate::commands::ConfigStore;
use crate::desktop::activity::{activity_file, ActivityStore};
use crate::desktop::autostart::{carry_over_autostart, AutostartCall, ElectronLoginItem, AUTOSTART_CARRIED_KEY};
use crate::desktop::clock::SystemClock;
use crate::desktop::file_drop::{parse_request, reply, FILE_PATHS_EVENT};
use crate::desktop::logger::{LogError, LogLevel, Logger};
use crate::desktop::memory::{memory_target, MemoryTarget};
use crate::desktop::notifications::{notification_for, notify, DesktopNotification, Notifier, NotifyEvent};
use crate::desktop::tray::{
    flyout_reveal, on_close_requested, position_flyout, tray_action, CloseDecision, Rect, TrayAction, TrayGesture,
    WindowEffect, FLYOUT_HEIGHT, FLYOUT_WIDTH, TRAY_TOOLTIP,
};
use crate::desktop::whats_new::{parse_whats_new, whats_new_decision, WhatsNewDecision, WHATS_NEW_SEEN_KEY};
use crate::desktop::window_guards::{window_open_decision, NavigationGuard, WindowOpenDecision};

pub const MAIN_WINDOW: &str = "main";
pub const FLYOUT_WINDOW: &str = "tray";
pub const WHATS_NEW_WINDOW: &str = "whatsnew";
const TRAY_ID: &str = "main";

/// The highlights the renderer's What's New view shows, read at build time
/// from the same file.
const WHATS_NEW_JSON: &str = include_str!("../../src/whatsNew.json");

/// How often pending activity changes are written to `activity.json`.
const ACTIVITY_FLUSH_INTERVAL: Duration = Duration::from_secs(1);

const WINDOW_BACKGROUND: Color = Color(0x0F, 0x14, 0x19, 0xFF);

// ---------------------------------------------------------------------------
// userData
// ---------------------------------------------------------------------------

/// The folder `WINRAID_USER_DATA` points at, when set and non-empty.
pub fn user_data_override() -> Option<PathBuf> {
    std::env::var_os("WINRAID_USER_DATA").filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

/// The Electron build's userData folder (`%APPDATA%\WinRaid` on Windows: the
/// per-user config directory plus the product name, as Electron resolves
/// it), or the `WINRAID_USER_DATA` override.
pub fn user_data_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    match user_data_override() {
        Some(dir) => Ok(dir),
        None => app
            .path()
            .config_dir()
            .map(|config_dir| config_dir.join("WinRaid"))
            .map_err(|error| format!("The settings folder could not be located: {error}")),
    }
}

// ---------------------------------------------------------------------------
// Log
// ---------------------------------------------------------------------------

/// The one log every part of the backend writes to. Empty when the log file
/// could not be opened; the app runs on without it.
pub struct LogState {
    logger: Mutex<Option<Logger>>,
}

impl LogState {
    pub fn open(user_data: Option<&Path>) -> LogState {
        let logger = match user_data {
            Some(dir) => match Logger::open(dir, Arc::new(SystemClock)) {
                Ok(logger) => Some(logger),
                Err(LogError::Unavailable(reason) | LogError::Io(reason)) => {
                    eprintln!("[log] the log file is unavailable: {reason}");
                    None
                }
            },
            None => None,
        };
        LogState { logger: Mutex::new(logger) }
    }

    /// The file currently written, for `log:get-path` and `log:reveal`.
    pub fn path(&self) -> Option<PathBuf> {
        self.logger.lock().ok()?.as_ref().map(Logger::path)
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut guard = self.logger.lock().map_err(|_| "The log is unavailable after an internal error.".to_string())?;
        match guard.as_mut() {
            Some(logger) => logger.clear().map_err(|error| match error {
                LogError::Unavailable(reason) | LogError::Io(reason) => reason,
            }),
            None => Ok(()),
        }
    }
}

/// Writes one line to the log and pushes it to the renderer as `log:entry`.
pub fn log<R: Runtime>(app: &AppHandle<R>, level: LogLevel, message: &str) {
    match level {
        LogLevel::Info => println!("[winraid/info] {message}"),
        LogLevel::Warn | LogLevel::Error => eprintln!("[winraid/{}] {message}", level.as_str()),
    }
    let entry = app
        .try_state::<LogState>()
        .and_then(|state| state.logger.lock().ok().and_then(|mut guard| guard.as_mut().map(|logger| logger.log(level, message))));
    if let Some(entry) = entry {
        let _ = app.emit("log:entry", entry);
    }
}

// ---------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------

pub struct ActivityState {
    pub store: Mutex<ActivityStore>,
}

impl ActivityState {
    pub fn open(user_data: Option<&Path>) -> ActivityState {
        let clock = Arc::new(SystemClock);
        let store = match user_data {
            Some(dir) => ActivityStore::open(&activity_file(dir), clock),
            None => ActivityStore::in_memory(clock),
        };
        ActivityState { store: Mutex::new(store) }
    }
}

/// Records a user-facing operation and pushes it to the renderer as
/// `activity:entry`.
pub fn record_activity<R: Runtime>(app: &AppHandle<R>, entry: Value) {
    let stamped = app
        .try_state::<ActivityState>()
        .and_then(|state| state.store.lock().ok().map(|mut store| store.push(entry)));
    if let Some(stamped) = stamped {
        let _ = app.emit("activity:entry", stamped);
    }
}

/// Writes pending activity changes now.
pub fn flush_activity<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<ActivityState>() else { return };
    let result = match state.store.lock() {
        Ok(mut store) => store.flush(),
        Err(_) => return,
    };
    if let Err(error) = result {
        log(app, LogLevel::Warn, &format!("Activity history could not be saved: {error:?}"));
    }
}

/// Flushes the activity feed on a short timer for the life of the app.
pub fn start_activity_flusher<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(ACTIVITY_FLUSH_INTERVAL);
        flush_activity(&app);
    });
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// Window state shared by the tray, the flyout and the main window.
#[derive(Default)]
pub struct ShellState {
    quitting: AtomicBool,
    flyout_painted: AtomicBool,
    /// A reveal waiting for the flyout's first paint: whether it is a reopen.
    flyout_pending: Mutex<Option<bool>>,
    /// Where the tray icon was at its last click, in screen pixels.
    tray_rect: Mutex<Option<Rect>>,
}

/// The URL the app's own page is served from: the dev server in a dev
/// build, Tauri's app origin in a packaged one.
fn app_url<R: Runtime>(app: &AppHandle<R>) -> String {
    match (tauri::is_dev(), app.config().build.dev_url.as_ref()) {
        (true, Some(dev_url)) => dev_url.to_string(),
        _ => "http://tauri.localhost/".to_string(),
    }
}

/// Applies the navigation guards to a window being built: no new windows,
/// and no navigation away from the app's own page.
fn guarded<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
    app: &AppHandle<R>,
) -> WebviewWindowBuilder<'a, R, M> {
    let guard = NavigationGuard::new(&app_url(app)).ok().map(Arc::new);
    builder
        .on_navigation(move |url| guard.as_ref().is_some_and(|guard| guard.allows(url.as_str())))
        .on_new_window(|url, _features| match window_open_decision(url.as_str()) {
            WindowOpenDecision::Deny => NewWindowResponse::Deny,
        })
}

/// Asks WebView2 to trim (hidden) or restore (shown) the window's memory use.
/// Runtimes without the interface, and other platforms, ignore the request.
fn set_memory_target<R: Runtime>(window: &WebviewWindow<R>, visible: bool) {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        };
        use windows::core::Interface;

        let level = match memory_target(visible) {
            MemoryTarget::Normal => COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
            MemoryTarget::Low => COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        };
        let _ = window.with_webview(move |webview| {
            // SAFETY: the controller is a live COM object owned by the window,
            // and this closure runs on the thread that created it.
            unsafe {
                let controller = webview.controller();
                // Hiding the window alone leaves the web view believing it is
                // on screen, so the GPU process keeps its tiles and surfaces.
                let _ = controller.SetIsVisible(visible);
                if let Ok(core) = controller.CoreWebView2() {
                    if let Ok(core) = core.cast::<ICoreWebView2_19>() {
                        let _ = core.SetMemoryUsageTargetLevel(level);
                    }
                }
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (window, visible);
}

/// Answers the renderer's `winraid-file-paths` web messages: the page posts
/// its dropped `File` objects with the request, WebView2 passes them to the
/// host as `ICoreWebView2File`s, and their paths go back as a `file-paths`
/// event. Any other web message (Tauri's own IPC) is left untouched.
fn register_file_path_replies<R: Runtime>(window: &WebviewWindow<R>) {
    #[cfg(windows)]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs2,
        };
        use webview2_com::{take_pwstr, WebMessageReceivedEventHandler};
        use windows::core::Interface;

        let target = window.clone();
        let _ = window.with_webview(move |webview| {
            // SAFETY: the controller is a live COM object owned by the window,
            // this closure runs on the thread that created it, and the handler
            // runs on that same thread.
            unsafe {
                let Ok(core) = webview.controller().CoreWebView2() else { return };
                let handler = WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut message = windows::core::PWSTR::null();
                    if args.TryGetWebMessageAsString(&mut message).is_err() {
                        return Ok(());
                    }
                    let Some(id) = parse_request(&take_pwstr(message)) else { return Ok(()) };

                    let mut paths = Vec::new();
                    if let Ok(args) = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>() {
                        if let Ok(objects) = args.AdditionalObjects() {
                            let mut count = 0u32;
                            let _ = objects.Count(&mut count);
                            for index in 0..count {
                                let Ok(object) = objects.GetValueAtIndex(index) else { continue };
                                let Ok(file) = object.cast::<ICoreWebView2File>() else { continue };
                                let mut path = windows::core::PWSTR::null();
                                if file.Path(&mut path).is_ok() {
                                    paths.push(take_pwstr(path));
                                }
                            }
                        }
                    }
                    let _ = target.emit(FILE_PATHS_EVENT, reply(id, paths));
                    Ok(())
                }));
                let mut token = Default::default();
                let _ = core.add_WebMessageReceived(&handler, &mut token);
            }
        });
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        let _ = (parse_request, reply, FILE_PATHS_EVENT);
    }
}

/// Creates the main window from its `tauri.conf.json` entry, hidden when the
/// launch starts in the tray, with close-to-tray and the maximize event.
pub fn create_main_window<R: Runtime>(app: &AppHandle<R>, start_hidden: bool) -> tauri::Result<WebviewWindow<R>> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW)
        .cloned()
        .unwrap_or_default();
    let window = guarded(WebviewWindowBuilder::from_config(app, &config)?, app).visible(!start_hidden).build()?;
    set_memory_target(&window, !start_hidden);
    register_file_path_replies(&window);

    let maximized = Arc::new(AtomicBool::new(window.is_maximized().unwrap_or(false)));
    let watched = window.clone();
    let handle = app.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::Resized(_) => {
            let now = watched.is_maximized().unwrap_or(false);
            if maximized.swap(now, Ordering::SeqCst) != now {
                let _ = watched.emit("window:maximized-changed", now);
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            let quitting = handle.state::<ShellState>().quitting.load(Ordering::SeqCst);
            if on_close_requested(quitting) == CloseDecision::HideToTray {
                api.prevent_close();
                let _ = watched.hide();
                set_memory_target(&watched, false);
            }
        }
        _ => {}
    });
    Ok(window)
}

/// Opens the What's New window, or focuses it when it is open already.
pub fn open_whats_new<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window(WHATS_NEW_WINDOW) {
        return window.set_focus();
    }
    let builder = WebviewWindowBuilder::new(app, WHATS_NEW_WINDOW, WebviewUrl::App("#whatsnew".into()))
        .title("What’s New")
        .inner_size(560.0, 680.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .background_color(WINDOW_BACKGROUND);
    guarded(builder, app).build()?;
    Ok(())
}

pub fn close_whats_new<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window(WHATS_NEW_WINDOW) {
        let _ = window.close();
    }
}

/// Creates the hidden tray flyout: a small frameless window rendering the
/// renderer's `#tray` view, dismissed when it loses focus. A reveal asked
/// for before its first paint runs once the page has loaded.
fn create_flyout<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<WebviewWindow<R>> {
    app.state::<ShellState>().flyout_painted.store(false, Ordering::SeqCst);
    let builder = WebviewWindowBuilder::new(app, FLYOUT_WINDOW, WebviewUrl::App("#tray".into()))
        .title("WinRaid")
        .inner_size(f64::from(FLYOUT_WIDTH), f64::from(FLYOUT_HEIGHT))
        .visible(false)
        .focused(false)
        .decorations(false)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .transparent(true)
        .shadow(false)
        .on_page_load(|window, payload| {
            if payload.event() != PageLoadEvent::Finished {
                return;
            }
            let app = window.app_handle();
            let state = app.state::<ShellState>();
            state.flyout_painted.store(true, Ordering::SeqCst);
            let pending = state.flyout_pending.lock().ok().and_then(|mut pending| pending.take());
            if let Some(is_reopen) = pending {
                apply_effects(app, flyout_reveal(is_reopen));
            }
        });
    let window = guarded(builder, app).build()?;

    let watched = window.clone();
    let handle = app.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::Focused(false) => {
            let _ = watched.hide();
        }
        WindowEvent::Destroyed => {
            handle.state::<ShellState>().flyout_painted.store(false, Ordering::SeqCst);
        }
        _ => {}
    });
    Ok(window)
}

/// `showTrayFlyout`: creates the flyout on first use and reveals it, after
/// its first paint when it has not painted yet.
pub fn show_flyout<R: Runtime>(app: &AppHandle<R>) {
    let is_reopen = app.get_webview_window(FLYOUT_WINDOW).is_some();
    if !is_reopen {
        if let Err(error) = create_flyout(app) {
            log(app, LogLevel::Error, &format!("The tray flyout could not be opened: {error}"));
            return;
        }
    }
    let state = app.state::<ShellState>();
    if state.flyout_painted.load(Ordering::SeqCst) {
        apply_effects(app, flyout_reveal(is_reopen));
    } else if let Ok(mut pending) = state.flyout_pending.lock() {
        *pending = Some(is_reopen);
    }
}

fn to_rect(rect: &tauri::Rect) -> Rect {
    let position = rect.position.to_physical::<i32>(1.0);
    let size = rect.size.to_physical::<i32>(1.0);
    Rect { x: position.x, y: position.y, width: size.width, height: size.height }
}

/// `positionTrayFlyout`: anchors the flyout to the tray icon inside the work
/// area of the display the icon is on.
fn position_flyout_window<R: Runtime>(app: &AppHandle<R>, flyout: &WebviewWindow<R>) {
    let state = app.state::<ShellState>();
    let remembered = state.tray_rect.lock().ok().and_then(|rect| *rect);
    let tray = remembered.or_else(|| {
        app.tray_by_id(TRAY_ID).and_then(|tray| tray.rect().ok().flatten()).map(|rect| to_rect(&rect))
    });
    let (Some(tray), Ok(size)) = (tray, flyout.outer_size()) else { return };
    let Ok(Some(monitor)) = app.monitor_from_point(f64::from(tray.x), f64::from(tray.y)) else { return };
    let area = monitor.work_area();
    let placed = position_flyout(
        tray,
        Rect { x: 0, y: 0, width: size.width as i32, height: size.height as i32 },
        Rect {
            x: area.position.x,
            y: area.position.y,
            width: area.size.width as i32,
            height: area.size.height as i32,
        },
    );
    let _ = flyout.set_position(PhysicalPosition::new(placed.x, placed.y));
}

/// Carries out window effects decided by [`crate::desktop::tray`].
pub fn apply_effects<R: Runtime>(app: &AppHandle<R>, effects: Vec<WindowEffect>) {
    let main = app.get_webview_window(MAIN_WINDOW);
    let flyout = app.get_webview_window(FLYOUT_WINDOW);
    for effect in effects {
        match effect {
            WindowEffect::RestoreMain => {
                let _ = main.as_ref().map(WebviewWindow::unminimize);
            }
            WindowEffect::ShowMain => {
                if let Some(main) = main.as_ref() {
                    let _ = main.show();
                    set_memory_target(main, true);
                }
            }
            WindowEffect::FocusMain => {
                let _ = main.as_ref().map(WebviewWindow::set_focus);
            }
            WindowEffect::HideMain => {
                if let Some(main) = main.as_ref() {
                    let _ = main.hide();
                    set_memory_target(main, false);
                }
            }
            WindowEffect::PositionFlyout => {
                if let Some(flyout) = flyout.as_ref() {
                    position_flyout_window(app, flyout);
                }
            }
            WindowEffect::ShowFlyout => {
                let _ = flyout.as_ref().map(WebviewWindow::show);
            }
            WindowEffect::FocusFlyout => {
                let _ = flyout.as_ref().map(WebviewWindow::set_focus);
            }
            WindowEffect::HideFlyout => {
                let _ = flyout.as_ref().map(WebviewWindow::hide);
            }
            WindowEffect::EmitToMain { channel, payload } => {
                let _ = app.emit_to(MAIN_WINDOW, &channel, payload);
            }
            WindowEffect::EmitToFlyout { channel, payload } => {
                let _ = app.emit_to(FLYOUT_WINDOW, &channel, payload);
            }
            WindowEffect::MarkQuitting => app.state::<ShellState>().quitting.store(true, Ordering::SeqCst),
            WindowEffect::Quit => app.exit(0),
        }
    }
}

/// Whether the flyout exists and has painted, so a reveal can run at once.
pub fn flyout_ready<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window(FLYOUT_WINDOW).is_some() && app.state::<ShellState>().flyout_painted.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Tray icon
// ---------------------------------------------------------------------------

/// The tray icon with the app icon and tooltip; clicks open the flyout and a
/// double click raises the main window.
pub fn create_tray<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let Some(icon) = app.default_window_icon().cloned() else {
        log(app, LogLevel::Warn, "No app icon available: tray disabled.");
        return Ok(());
    };
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip(TRAY_TOOLTIP)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            let (gesture, rect) = match event {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } => {
                    (TrayGesture::Click, rect)
                }
                TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, rect, .. } => {
                    (TrayGesture::RightClick, rect)
                }
                TrayIconEvent::DoubleClick { button: MouseButton::Left, rect, .. } => (TrayGesture::DoubleClick, rect),
                _ => return,
            };
            let app = tray.app_handle();
            if let Ok(mut remembered) = app.state::<ShellState>().tray_rect.lock() {
                *remembered = Some(to_rect(&rect));
            }
            match tray_action(gesture) {
                TrayAction::ShowFlyout => show_flyout(app),
                TrayAction::ShowMain => apply_effects(app, vec![WindowEffect::ShowMain, WindowEffect::FocusMain]),
            }
        })
        .build(app)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// Desktop notifications through the notification plugin.
pub struct TauriNotifier<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> TauriNotifier<R> {
    pub fn new(app: &AppHandle<R>) -> TauriNotifier<R> {
        TauriNotifier { app: app.clone() }
    }
}

impl<R: Runtime> Notifier for TauriNotifier<R> {
    fn is_supported(&self) -> bool {
        matches!(self.app.notification().permission_state(), Ok(PermissionState::Granted))
    }

    fn show(&self, notification: &DesktopNotification) {
        if let Err(error) = self.app.notification().builder().title(&notification.title).body(&notification.body).show() {
            log(&self.app, LogLevel::Warn, &format!("A desktop notification could not be shown: {error}"));
        }
    }
}

/// Raises the notification `event` calls for, if any. The entry point the
/// transfer engine and the updater call.
pub fn notify_event<R: Runtime>(app: &AppHandle<R>, event: &NotifyEvent) {
    if let Some(notification) = notification_for(event) {
        notify(&TauriNotifier::new(app), &notification.title, &notification.body);
    }
}

// ---------------------------------------------------------------------------
// Launch-time steps
// ---------------------------------------------------------------------------

/// Reads the Electron build's `Run` entry and its Task Manager record (the
/// two values the carry-over needs, and nothing else).
#[cfg(windows)]
fn read_electron_login_item() -> ElectronLoginItem {
    use crate::desktop::autostart::{ELECTRON_RUN_VALUE_NAMES, RUN_KEY, STARTUP_APPROVED_RUN_KEY};
    use windows::core::HSTRING;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_ANY, RRF_RT_REG_BINARY};

    let value_exists = |key: &str, name: &str| {
        // SAFETY: only the value's presence is queried; no buffer is passed.
        let status =
            unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_ANY, None, None, None) };
        status == ERROR_SUCCESS
    };
    let read_binary = |key: &str, name: &str| -> Option<Vec<u8>> {
        let (key, name) = (HSTRING::from(key), HSTRING::from(name));
        let mut size = 0u32;
        // SAFETY: the first call only reports the size; the second writes at
        // most `size` bytes into a buffer of that length.
        unsafe {
            if RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_BINARY, None, None, Some(&mut size)) != ERROR_SUCCESS {
                return None;
            }
            let mut bytes = vec![0u8; size as usize];
            if RegGetValueW(
                HKEY_CURRENT_USER,
                &key,
                &name,
                RRF_RT_REG_BINARY,
                None,
                Some(bytes.as_mut_ptr().cast()),
                Some(&mut size),
            ) != ERROR_SUCCESS
            {
                return None;
            }
            bytes.truncate(size as usize);
            Some(bytes)
        }
    };

    for name in ELECTRON_RUN_VALUE_NAMES {
        if value_exists(RUN_KEY, name) {
            return ElectronLoginItem { run_value_present: true, startup_approved: read_binary(STARTUP_APPROVED_RUN_KEY, name) };
        }
    }
    ElectronLoginItem::default()
}

#[cfg(not(windows))]
fn read_electron_login_item() -> ElectronLoginItem {
    ElectronLoginItem::default()
}

/// Deletes the Electron build's `Run` entry and its Task Manager record once
/// the choice lives in the plugin's entry. A value that is already gone is
/// not an error.
#[cfg(windows)]
fn remove_electron_login_item() {
    use crate::desktop::autostart::{electron_values_to_remove, RUN_KEY, STARTUP_APPROVED_RUN_KEY};
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};

    for name in electron_values_to_remove() {
        for key in [RUN_KEY, STARTUP_APPROVED_RUN_KEY] {
            // SAFETY: deletes one named value under a per-user key; no buffers.
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name)) };
        }
    }
}

#[cfg(not(windows))]
fn remove_electron_login_item() {}

/// Carries the "start with Windows" choice over to the autostart plugin
/// once, then records that it ran. Skipped for a `WINRAID_USER_DATA` run:
/// the plugin's entry is per user, not per data folder, so a test run must
/// not change what the installed app does at sign-in.
pub fn carry_over_autostart_once<R: Runtime>(app: &AppHandle<R>) {
    if user_data_override().is_some() {
        log(app, LogLevel::Info, "Autostart carry-over skipped: WINRAID_USER_DATA is set");
        return;
    }
    let store = app.state::<ConfigStore>();
    if store.load_status().is_err() {
        return;
    }
    let carried = store.get(AUTOSTART_CARRIED_KEY) == Some(Value::Bool(true));
    let call = carry_over_autostart(&read_electron_login_item(), carried);
    let autolaunch = app.autolaunch();
    let result = match call {
        AutostartCall::Leave => return,
        AutostartCall::Enable => autolaunch.enable(),
        AutostartCall::Disable => match autolaunch.is_enabled() {
            Ok(true) => autolaunch.disable(),
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        },
    };
    match result {
        Ok(()) => {
            log(app, LogLevel::Info, &format!("Start with Windows carried over from the Electron build: {call:?}"));
            remove_electron_login_item();
            if let Err(reason) = store.set_backend(AUTOSTART_CARRIED_KEY, Value::Bool(true)) {
                log(app, LogLevel::Warn, &format!("The autostart carry-over could not be recorded: {reason}"));
            }
        }
        Err(error) => log(app, LogLevel::Warn, &format!("Start with Windows could not be carried over: {error}")),
    }
}

/// Opens What's New once per version. A launch that starts hidden in the
/// tray leaves it for the next launch that shows a window.
pub fn whats_new_on_launch<R: Runtime>(app: &AppHandle<R>, start_hidden: bool) {
    let store = app.state::<ConfigStore>();
    if store.load_status().is_err() {
        return;
    }
    let version = app.package_info().version.to_string();
    let notes = parse_whats_new(WHATS_NEW_JSON);
    let seen = store.get(WHATS_NEW_SEEN_KEY);
    if whats_new_decision(&version, &notes, seen.as_ref()) != WhatsNewDecision::Show || start_hidden {
        return;
    }
    if let Err(error) = open_whats_new(app) {
        log(app, LogLevel::Warn, &format!("What's New could not be opened: {error}"));
        return;
    }
    if let Err(reason) = store.set_backend(WHATS_NEW_SEEN_KEY, Value::String(version)) {
        log(app, LogLevel::Warn, &format!("What's New could not be marked as seen: {reason}"));
    }
}

/// `{ ok }`, the reply of the window and reveal commands.
#[derive(Serialize)]
pub struct OkReply {
    pub ok: bool,
}
