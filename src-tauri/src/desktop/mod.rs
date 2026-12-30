//! Desktop integration ported from the Electron main process: the log file,
//! the activity feed, tray and window lifecycle, navigation guards, What's
//! New, autostart and notifications. Everything here is plain logic with no
//! Tauri types, so it is tested directly; the shell wires it to Tauri's
//! tray, windows, events and plugins.

pub mod activity;
pub mod activity_format;
pub mod autostart;
pub mod clock;
pub mod file_drop;
pub mod logger;
pub mod memory;
pub mod notifications;
pub mod renderer_log;
pub mod system;
pub mod tray;
pub mod whats_new;
pub mod window_guards;
