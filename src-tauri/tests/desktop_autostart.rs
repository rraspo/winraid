//! Acceptance tests for carrying the "start with Windows" choice over to the
//! autostart plugin. The Electron build never registers itself (no
//! `app.setLoginItemSettings`, no installer entry), so the only choice to
//! carry is a `Run` entry the user made, possibly switched off in Task
//! Manager.

use winraid_lib::desktop::autostart::{
    carry_over_autostart, electron_values_to_remove, startup_approved_state, AutostartCall, ElectronLoginItem,
    AUTOSTART_CARRIED_KEY, ELECTRON_RUN_VALUE_NAMES, PLUGIN_RUN_VALUE_NAME, RUN_KEY, STARTUP_APPROVED_RUN_KEY,
};

fn item(run_value_present: bool, startup_approved: Option<Vec<u8>>) -> ElectronLoginItem {
    ElectronLoginItem { run_value_present, startup_approved }
}

#[test]
fn the_registry_locations_are_the_per_user_run_and_startup_approved_keys() {
    assert_eq!(RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Run");
    assert_eq!(STARTUP_APPROVED_RUN_KEY, r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
    assert_eq!(ELECTRON_RUN_VALUE_NAMES, &["com.winraid.app", "WinRaid"]);
    assert_eq!(AUTOSTART_CARRIED_KEY, "autostartCarriedOver");
    assert!(!winraid_lib::config::CONFIG_SET_ALLOWLIST.contains(&AUTOSTART_CARRIED_KEY));
}

#[test]
fn startup_approved_reads_enabled_and_switched_off_records() {
    assert_eq!(startup_approved_state(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Some(true));
    assert_eq!(startup_approved_state(&[0x06, 0, 0, 0]), Some(true));
    assert_eq!(startup_approved_state(&[0x03, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0, 0, 0]), Some(false));
    assert_eq!(startup_approved_state(&[0x07]), Some(false));
}

#[test]
fn startup_approved_with_no_usable_record_reads_as_none() {
    assert_eq!(startup_approved_state(&[]), None);
    assert_eq!(startup_approved_state(&[0x00, 0x02]), None);
    assert_eq!(startup_approved_state(&[0xff]), None);
}

#[test]
fn a_user_who_never_set_up_autostart_does_not_get_it() {
    assert_eq!(carry_over_autostart(&ElectronLoginItem::default(), false), AutostartCall::Disable);
}

#[test]
fn an_entry_with_no_task_manager_record_is_carried_over_as_enabled() {
    assert_eq!(carry_over_autostart(&item(true, None), false), AutostartCall::Enable);
}

#[test]
fn an_entry_enabled_in_task_manager_is_carried_over_as_enabled() {
    assert_eq!(carry_over_autostart(&item(true, Some(vec![0x02, 0, 0, 0])), false), AutostartCall::Enable);
}

#[test]
fn an_entry_switched_off_in_task_manager_is_carried_over_as_disabled() {
    assert_eq!(carry_over_autostart(&item(true, Some(vec![0x03, 1, 2, 3])), false), AutostartCall::Disable);
}

#[test]
fn an_unreadable_task_manager_record_does_not_switch_an_entry_off() {
    assert_eq!(carry_over_autostart(&item(true, Some(vec![])), false), AutostartCall::Enable);
}

#[test]
fn a_leftover_task_manager_record_without_an_entry_enables_nothing() {
    assert_eq!(carry_over_autostart(&item(false, Some(vec![0x02, 0, 0, 0])), false), AutostartCall::Disable);
}

#[test]
fn once_carried_over_the_choice_is_left_to_the_plugin() {
    assert_eq!(carry_over_autostart(&item(true, None), true), AutostartCall::Leave);
    assert_eq!(carry_over_autostart(&ElectronLoginItem::default(), true), AutostartCall::Leave);
    assert_eq!(carry_over_autostart(&item(true, Some(vec![0x03])), true), AutostartCall::Leave);
}

#[test]
fn the_old_electron_entry_is_cleaned_up_but_never_the_plugins_own() {
    let removed = electron_values_to_remove();
    assert!(removed.contains(&"com.winraid.app"), "the Electron login item is removed once carried over");
    assert!(!removed.contains(&PLUGIN_RUN_VALUE_NAME), "the plugin writes its own entry under this name");
    assert!(removed.iter().all(|name| ELECTRON_RUN_VALUE_NAMES.contains(name)));
}
