//! The updater's decisions: the status events and replies the renderer's
//! update UI reads (the shapes `electron/main.js` sends), and the phase
//! machine that keeps one check/download running at a time.

use serde_json::json;
use winraid_lib::updater::{
    check_reply, download_percent, unavailable_reply, Begin, Phase, PercentGate, UpdateStatus,
};

#[test]
fn status_events_carry_the_electron_shapes() {
    assert_eq!(UpdateStatus::Checking.payload(), json!({ "status": "checking" }));
    assert_eq!(
        UpdateStatus::Available { version: "4.0.0".into() }.payload(),
        json!({ "status": "available", "version": "4.0.0" })
    );
    assert_eq!(
        UpdateStatus::UpToDate { version: "3.2.0".into() }.payload(),
        json!({ "status": "up-to-date", "version": "3.2.0" })
    );
    assert_eq!(UpdateStatus::Downloading { percent: 42 }.payload(), json!({ "status": "downloading", "percent": 42 }));
    assert_eq!(
        UpdateStatus::Ready { version: "4.0.0".into() }.payload(),
        json!({ "status": "ready", "version": "4.0.0" })
    );
    assert_eq!(
        UpdateStatus::Error { message: "offline".into() }.payload(),
        json!({ "status": "error", "error": "offline" })
    );
}

#[test]
fn a_manual_check_replies_with_the_latest_version_or_the_error() {
    assert_eq!(check_reply(Ok("4.0.0".into())), json!({ "ok": true, "version": "4.0.0" }));
    assert_eq!(check_reply(Err("offline".into())), json!({ "ok": false, "error": "offline" }));
}

#[test]
fn a_dev_build_says_why_the_updater_is_off() {
    assert_eq!(unavailable_reply(), json!({ "ok": false, "error": "Not available in development mode" }));
}

#[test]
fn download_percent_is_rounded_and_clamped() {
    assert_eq!(download_percent(0, Some(200)), 0);
    assert_eq!(download_percent(100, Some(200)), 50);
    assert_eq!(download_percent(1, Some(3)), 33);
    assert_eq!(download_percent(500, Some(200)), 100, "never above 100");
}

#[test]
fn download_percent_is_zero_when_the_size_is_unknown_or_empty() {
    assert_eq!(download_percent(100, None), 0);
    assert_eq!(download_percent(100, Some(0)), 0);
}

#[test]
fn the_percent_gate_emits_only_when_the_number_changes() {
    let mut gate = PercentGate::default();
    assert_eq!(gate.next(1, Some(1000)), Some(0));
    assert_eq!(gate.next(2, Some(1000)), None, "still 0%");
    assert_eq!(gate.next(10, Some(1000)), Some(1));
    assert_eq!(gate.next(10, Some(1000)), None);
    assert_eq!(gate.next(1000, Some(1000)), Some(100));
}

#[test]
fn a_check_runs_only_from_idle() {
    let mut phase = Phase::Idle;
    assert_eq!(phase.begin(), Begin::Run);
    assert_eq!(phase.begin(), Begin::InProgress, "a second check while one runs is ignored");
}

#[test]
fn a_ready_update_is_reported_again_instead_of_downloaded_twice() {
    let mut phase = Phase::Idle;
    phase.begin();
    phase.finish_ready("4.0.0".into());
    assert_eq!(phase.begin(), Begin::AlreadyReady("4.0.0".into()));
}

#[test]
fn a_failed_or_empty_check_returns_to_idle() {
    let mut phase = Phase::Idle;
    phase.begin();
    phase.finish_idle();
    assert_eq!(phase.begin(), Begin::Run);
}

#[test]
fn install_takes_the_ready_version_only_once() {
    let mut phase = Phase::Idle;
    assert_eq!(phase.take_ready(), None, "nothing downloaded");
    phase.begin();
    assert_eq!(phase.take_ready(), None, "still downloading");
    phase.finish_ready("4.0.0".into());
    assert_eq!(phase.take_ready(), Some("4.0.0".to_string()));
    assert_eq!(phase.take_ready(), None);
}
