//! Carrying the user's "start with Windows" choice over from the Electron
//! build to Tauri's autostart plugin.
//!
//! The Electron build never calls `app.setLoginItemSettings`, and its NSIS
//! installer adds no startup entry, so the only way a user has it starting
//! with Windows today is a per-user `Run` value they (or a tool) created for
//! it, which Task Manager's Startup tab can then switch off through the
//! matching `StartupApproved\Run` value. The shell reads those two values
//! (and nothing else) and this module decides the plugin call. The carry-over
//! happens once: afterwards the plugin's own entry is the user's choice.

/// The per-user `Run` key, under `HKEY_CURRENT_USER`.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Where Task Manager records a `Run` entry being switched off, under
/// `HKEY_CURRENT_USER`; same value name as in [`RUN_KEY`].
pub const STARTUP_APPROVED_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Value names an Electron-build entry can have under [`RUN_KEY`]: Electron
/// names a login item after the app's AppUserModelId (the electron-builder
/// `appId`), and a hand-made entry is usually the product name.
pub const ELECTRON_RUN_VALUE_NAMES: &[&str] = &["com.winraid.app", "WinRaid"];

/// The value name the autostart plugin writes its own entry under (the
/// product name), shared with a hand-made Electron entry.
pub const PLUGIN_RUN_VALUE_NAME: &str = "WinRaid";

/// The Electron entries to delete once the choice is carried over, so the
/// old build does not also start at sign-in. The plugin's own name is left:
/// enabling the plugin rewrites that value to point at this build.
pub fn electron_values_to_remove() -> Vec<&'static str> {
    ELECTRON_RUN_VALUE_NAMES.iter().copied().filter(|name| *name != PLUGIN_RUN_VALUE_NAME).collect()
}

/// Top-level config key set once the carry-over has run.
pub const AUTOSTART_CARRIED_KEY: &str = "autostartCarriedOver";

/// What the shell found for the Electron build's entry.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ElectronLoginItem {
    /// A value named one of [`ELECTRON_RUN_VALUE_NAMES`] exists under
    /// [`RUN_KEY`].
    pub run_value_present: bool,
    /// The raw bytes of the same-named value under
    /// [`STARTUP_APPROVED_RUN_KEY`], when there is one.
    pub startup_approved: Option<Vec<u8>>,
}

/// Reads a `StartupApproved` value: `Some(true)` when its first byte is
/// `0x02` or `0x06` (enabled), `Some(false)` when it is `0x03` or `0x07`
/// (switched off in Task Manager), `None` for an empty value or any other
/// first byte (no usable record).
pub fn startup_approved_state(bytes: &[u8]) -> Option<bool> {
    match bytes.first()? {
        0x02 | 0x06 => Some(true),
        0x03 | 0x07 => Some(false),
        _ => None,
    }
}

/// The autostart plugin call to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartCall {
    /// `enable()`: register this build to start with Windows (hidden, see
    /// [`crate::desktop::tray::START_HIDDEN_ARG`]).
    Enable,
    /// `disable()`: make sure this build does not start with Windows.
    Disable,
    /// Make no call: the choice was carried over already.
    Leave,
}

/// Decides the carry-over:
///
/// - `Leave` when `already_carried_over` (the config's
///   [`AUTOSTART_CARRIED_KEY`] is true).
/// - `Enable` when the Electron entry is present and not switched off
///   (its `StartupApproved` state is not `Some(false)`).
/// - `Disable` otherwise, which is what every user who never set one up gets:
///   the Electron build did not start with Windows, so neither does this one.
pub fn carry_over_autostart(electron: &ElectronLoginItem, already_carried_over: bool) -> AutostartCall {
    if already_carried_over {
        return AutostartCall::Leave;
    }
    let switched_off = electron.startup_approved.as_deref().and_then(startup_approved_state) == Some(false);
    if electron.run_value_present && !switched_off {
        AutostartCall::Enable
    } else {
        AutostartCall::Disable
    }
}
