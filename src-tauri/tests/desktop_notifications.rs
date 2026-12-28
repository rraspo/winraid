//! Acceptance tests for desktop notifications: which events raise one and
//! with what text (the `notify(...)` calls in `electron/transfer/engine.js`
//! and the updater in `electron/main.js`), and `notify` itself, mirroring the
//! notification cases of `electron/ipc-bridge.test.js`.

use std::cell::RefCell;

use winraid_lib::desktop::notifications::{notification_for, notify, DesktopNotification, NotifyEvent, Notifier};

struct FakeNotifier {
    supported: bool,
    shown: RefCell<Vec<DesktopNotification>>,
}

impl FakeNotifier {
    fn new(supported: bool) -> FakeNotifier {
        FakeNotifier { supported, shown: RefCell::new(Vec::new()) }
    }
}

impl Notifier for FakeNotifier {
    fn is_supported(&self) -> bool {
        self.supported
    }

    fn show(&self, notification: &DesktopNotification) {
        self.shown.borrow_mut().push(notification.clone());
    }
}

fn shown(title: &str, body: &str) -> Option<DesktopNotification> {
    Some(DesktopNotification { title: title.into(), body: body.into(), silent: false })
}

// ---------------------------------------------------------------------------
// ipc-bridge.test.js
// ---------------------------------------------------------------------------

// "shows a desktop notification when supported"
#[test]
fn shows_a_desktop_notification_when_supported() {
    let notifier = FakeNotifier::new(true);
    notify(&notifier, "Transfer complete", "movie.mkv");
    assert_eq!(
        notifier.shown.borrow().as_slice(),
        &[DesktopNotification { title: "Transfer complete".into(), body: "movie.mkv".into(), silent: false }]
    );
}

// "does not notify when notifications are unsupported"
#[test]
fn does_not_notify_when_notifications_are_unsupported() {
    let notifier = FakeNotifier::new(false);
    notify(&notifier, "Transfer complete", "movie.mkv");
    assert!(notifier.shown.borrow().is_empty());
}

// ---------------------------------------------------------------------------
// Triggers
// ---------------------------------------------------------------------------

#[test]
fn a_finished_upload_notifies_with_the_name_it_landed_under() {
    assert_eq!(
        notification_for(&NotifyEvent::TransferComplete { landed_name: "clip (1).mp4".into() }),
        shown("Transfer complete", "clip (1).mp4")
    );
}

#[test]
fn a_duplicate_on_the_remote_notifies_as_a_failure_that_kept_the_local_file() {
    assert_eq!(
        notification_for(&NotifyEvent::TransferConflict { filename: "clip.mp4".into() }),
        shown("Transfer failed", "clip.mp4: Already exists on remote — local file kept")
    );
}

#[test]
fn a_failed_upload_notifies_with_the_friendly_reason() {
    assert_eq!(
        notification_for(&NotifyEvent::TransferFailed { filename: "clip.mp4".into(), reason: "Permission denied".into() }),
        shown("Transfer failed", "clip.mp4: Permission denied")
    );
}

#[test]
fn a_downloaded_update_notifies_with_its_version() {
    assert_eq!(
        notification_for(&NotifyEvent::UpdateDownloaded { version: "3.3.0".into() }),
        shown("WinRaid update ready", "v3.3.0 — restart to apply.")
    );
}

#[test]
fn skips_cancellations_and_network_retries_stay_silent() {
    assert_eq!(notification_for(&NotifyEvent::TransferSkipped { filename: "a".into() }), None);
    assert_eq!(notification_for(&NotifyEvent::TransferCancelledInFlight { filename: "a".into() }), None);
    assert_eq!(notification_for(&NotifyEvent::TransferRequeued { filename: "a".into() }), None);
}
