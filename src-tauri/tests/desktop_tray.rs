//! Acceptance tests for tray gestures, tray commands, close-to-tray, single
//! instance, start hidden and flyout placement. Gesture cases mirror
//! `electron/tray-events.test.js`; the rest pin the `tray:*` handlers, the
//! main window's `close` handler, `second-instance` and `positionTrayFlyout`
//! in `electron/main.js`, which have no vitest suite.

use serde_json::{json, Value};
use winraid_lib::desktop::tray::{
    flyout_reveal, on_close_requested, position_flyout, second_instance_effects, starts_hidden, tray_action,
    tray_command_effects, CloseDecision, Rect, TrayAction, TrayCommand, TrayGesture, WindowEffect, FLYOUT_HEIGHT,
    FLYOUT_WIDTH, START_HIDDEN_ARG, TRAY_GESTURES, TRAY_TOOLTIP,
};

use WindowEffect::*;

// ---------------------------------------------------------------------------
// tray-events.test.js: "tray gestures"
// ---------------------------------------------------------------------------

// "opens the flyout on a right click"
#[test]
fn opens_the_flyout_on_a_right_click() {
    assert_eq!(tray_action(TrayGesture::RightClick), TrayAction::ShowFlyout);
}

// "opens the flyout on a left click"
#[test]
fn opens_the_flyout_on_a_left_click() {
    assert_eq!(tray_action(TrayGesture::Click), TrayAction::ShowFlyout);
}

// "raises the main window on a double click"
#[test]
fn raises_the_main_window_on_a_double_click() {
    assert_eq!(tray_action(TrayGesture::DoubleClick), TrayAction::ShowMain);
}

// "leaves no gesture unbound": every gesture the icon listens for leads
// somewhere, and the icon listens for exactly these three.
#[test]
fn leaves_no_gesture_unbound() {
    assert_eq!(TRAY_GESTURES, &[TrayGesture::Click, TrayGesture::RightClick, TrayGesture::DoubleClick]);
    for gesture in TRAY_GESTURES {
        let _ = tray_action(*gesture);
    }
}

#[test]
fn the_tray_icon_and_flyout_keep_the_electron_tooltip_and_size() {
    assert_eq!(TRAY_TOOLTIP, "WinRaid");
    assert_eq!((FLYOUT_WIDTH, FLYOUT_HEIGHT), (330, 300));
}

// ---------------------------------------------------------------------------
// tray:* commands
// ---------------------------------------------------------------------------

#[test]
fn show_main_raises_the_main_window_and_dismisses_the_flyout() {
    assert_eq!(tray_command_effects(&TrayCommand::ShowMain), vec![ShowMain, FocusMain, HideFlyout]);
}

#[test]
fn open_connection_raises_the_main_window_and_tells_it_which_connection() {
    assert_eq!(
        tray_command_effects(&TrayCommand::OpenConnection(json!("conn-1"))),
        vec![
            ShowMain,
            FocusMain,
            HideFlyout,
            EmitToMain { channel: "tray:open-connection".into(), payload: json!("conn-1") },
        ]
    );
}

#[test]
fn open_connection_passes_an_odd_argument_on_untouched() {
    let effects = tray_command_effects(&TrayCommand::OpenConnection(Value::Null));
    assert_eq!(effects.last(), Some(&EmitToMain { channel: "tray:open-connection".into(), payload: Value::Null }));
}

#[test]
fn quit_marks_a_real_quit_before_quitting() {
    assert_eq!(tray_command_effects(&TrayCommand::Quit), vec![MarkQuitting, Quit]);
}

#[test]
fn open_flyout_reveals_the_existing_flyout() {
    assert_eq!(tray_command_effects(&TrayCommand::OpenFlyout), flyout_reveal(true));
}

#[test]
fn a_first_reveal_positions_shows_and_focuses_the_flyout() {
    assert_eq!(flyout_reveal(false), vec![PositionFlyout, ShowFlyout, FocusFlyout]);
}

#[test]
fn a_reopen_also_tells_the_flyout_to_refresh() {
    assert_eq!(
        flyout_reveal(true),
        vec![
            PositionFlyout,
            ShowFlyout,
            FocusFlyout,
            EmitToFlyout { channel: "tray:opened".into(), payload: Value::Null },
        ]
    );
}

// ---------------------------------------------------------------------------
// Close to tray, single instance, start hidden
// ---------------------------------------------------------------------------

#[test]
fn closing_the_main_window_hides_it_to_the_tray() {
    assert_eq!(on_close_requested(false), CloseDecision::HideToTray);
}

#[test]
fn closing_during_a_real_quit_lets_the_window_close() {
    assert_eq!(on_close_requested(true), CloseDecision::Close);
}

#[test]
fn a_second_launch_shows_and_focuses_the_running_window() {
    assert_eq!(second_instance_effects(false), vec![ShowMain, FocusMain]);
}

#[test]
fn a_second_launch_restores_a_minimized_window_first() {
    assert_eq!(second_instance_effects(true), vec![RestoreMain, ShowMain, FocusMain]);
}

#[test]
fn an_autostart_launch_starts_hidden_and_a_normal_launch_does_not() {
    assert_eq!(START_HIDDEN_ARG, "--minimized");
    assert!(starts_hidden(&["--minimized".to_string()]));
    assert!(starts_hidden(&["--flag".to_string(), "--minimized".to_string()]));
    assert!(!starts_hidden(&[]));
    assert!(!starts_hidden(&["--minimised".to_string(), "minimized".to_string(), "--MINIMIZED".to_string()]));
}

// ---------------------------------------------------------------------------
// positionTrayFlyout
// ---------------------------------------------------------------------------

const FLYOUT: Rect = Rect { x: 0, y: 0, width: 330, height: 300 };
const WORK_AREA: Rect = Rect { x: 0, y: 0, width: 1920, height: 1040 };

#[test]
fn the_flyout_sits_centred_above_a_taskbar_tray_icon() {
    let tray = Rect { x: 1700, y: 1045, width: 24, height: 30 };
    // x = round(1700 + 12 - 165) = 1547; y = 1045 - 300 = 745, then clamped
    // so the flyout's bottom stays on the work area: 1040 - 300 = 740.
    assert_eq!(position_flyout(tray, FLYOUT, WORK_AREA), Rect { x: 1547, y: 740, width: 330, height: 300 });
}

#[test]
fn halves_round_up_like_math_round() {
    // 1700 + 12.5 - 165 = 1547.5 rounds to 1548.
    let tray = Rect { x: 1700, y: 1045, width: 25, height: 30 };
    assert_eq!(position_flyout(tray, FLYOUT, WORK_AREA).x, 1548);
}

#[test]
fn the_flyout_drops_below_an_icon_at_the_top_of_the_screen() {
    let work_area = Rect { x: 0, y: 40, width: 1920, height: 1040 };
    let tray = Rect { x: 1700, y: 5, width: 24, height: 30 };
    // Above would be y = -295, outside the work area: below is 5 + 30 = 35,
    // then clamped to the work area's top, 40.
    assert_eq!(position_flyout(tray, FLYOUT, work_area).y, 40);
}

#[test]
fn the_flyout_is_clamped_inside_the_work_area_at_the_right_edge() {
    let tray = Rect { x: 1900, y: 1045, width: 24, height: 30 };
    // Centred would be x = 1747, ending at 2077: clamped to 1920 - 330.
    assert_eq!(position_flyout(tray, FLYOUT, WORK_AREA).x, 1590);
}

#[test]
fn the_flyout_is_clamped_at_the_left_edge_of_a_secondary_display() {
    let work_area = Rect { x: -1280, y: 0, width: 1280, height: 984 };
    let tray = Rect { x: -1275, y: 990, width: 24, height: 30 };
    let placed = position_flyout(tray, FLYOUT, work_area);
    assert_eq!(placed.x, -1280);
    assert_eq!(placed.y, 984 - 300);
}

#[test]
fn a_flyout_larger_than_the_work_area_ends_at_the_far_edge() {
    let work_area = Rect { x: 0, y: 0, width: 300, height: 200 };
    let tray = Rect { x: 100, y: 190, width: 20, height: 10 };
    let placed = position_flyout(tray, FLYOUT, work_area);
    assert_eq!((placed.x, placed.y), (300 - 330, 200 - 300));
    assert_eq!((placed.width, placed.height), (330, 300));
}
