//! Desktop notifications: which events raise one and with what text,
//! mirroring the `notify(...)` calls in `electron/transfer/engine.js` and the
//! updater in `electron/main.js`, and `notify` in `electron/ipc-bridge.js`.

/// An event that may raise a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyEvent {
    /// An upload finished; `landed_name` is the name it landed under (a
    /// renamed duplicate's `name (n).ext`, otherwise the file name).
    TransferComplete { landed_name: String },
    /// An upload was skipped because the file is already on the remote.
    TransferSkipped { filename: String },
    /// An upload stopped because a file of that name exists on the remote
    /// and the connection does not rename duplicates.
    TransferConflict { filename: String },
    /// An upload failed; `reason` is the friendly error text.
    TransferFailed { filename: String, reason: String },
    /// A transfer finished after its job had been cancelled.
    TransferCancelledInFlight { filename: String },
    /// A network failure put the job back in the queue for a retry.
    TransferRequeued { filename: String },
    /// An app update finished downloading.
    UpdateDownloaded { version: String },
}

/// A notification to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    pub title: String,
    pub body: String,
    /// Always false: notifications play the system sound.
    pub silent: bool,
}

/// The notification for `event`, or `None` when it raises none:
///
/// | event                       | title                  | body |
/// |-----------------------------|------------------------|------|
/// | `TransferComplete`          | `Transfer complete`    | `<landed_name>` |
/// | `TransferConflict`          | `Transfer failed`      | `<filename>: Already exists on remote — local file kept` |
/// | `TransferFailed`            | `Transfer failed`      | `<filename>: <reason>` |
/// | `UpdateDownloaded`          | `WinRaid update ready` | `v<version> — restart to apply.` |
/// | `TransferSkipped`, `TransferCancelledInFlight`, `TransferRequeued` | none | |
pub fn notification_for(event: &NotifyEvent) -> Option<DesktopNotification> {
    let (title, body) = match event {
        NotifyEvent::TransferComplete { landed_name } => ("Transfer complete", landed_name.clone()),
        NotifyEvent::TransferConflict { filename } => {
            ("Transfer failed", format!("{filename}: Already exists on remote — local file kept"))
        }
        NotifyEvent::TransferFailed { filename, reason } => ("Transfer failed", format!("{filename}: {reason}")),
        NotifyEvent::UpdateDownloaded { version } => ("WinRaid update ready", format!("v{version} — restart to apply.")),
        NotifyEvent::TransferSkipped { .. }
        | NotifyEvent::TransferCancelledInFlight { .. }
        | NotifyEvent::TransferRequeued { .. } => return None,
    };
    Some(DesktopNotification { title: title.to_string(), body, silent: false })
}

/// The platform side of notifications.
pub trait Notifier {
    fn is_supported(&self) -> bool;
    fn show(&self, notification: &DesktopNotification);
}

/// Mirrors `notify(title, body)`: shows `{ title, body, silent: false }`
/// when the platform supports notifications; does nothing otherwise.
pub fn notify(notifier: &dyn Notifier, title: &str, body: &str) {
    if notifier.is_supported() {
        notifier.show(&DesktopNotification { title: title.to_string(), body: body.to_string(), silent: false });
    }
}
