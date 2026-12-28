//! One desktop notification per batch (`outcome` in
//! `electron/transfer/engine.js`): what finished since the engine was last
//! idle is gathered and reported once when the queue goes quiet, so a
//! 1,000-file folder does not raise 1,000 toasts. A batch of one reads as it
//! always has.

/// What finished since the last notification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BatchOutcome {
    completed: Vec<String>,
    failed: Vec<String>,
}

impl BatchOutcome {
    /// A real transfer finished; `landed_name` is the name it landed under
    /// (a renamed duplicate's `name (n).ext`, otherwise the file name).
    /// Skips are not recorded.
    pub fn completed(&mut self, landed_name: &str) {
        self.completed.push(landed_name.to_string());
    }

    /// A job failed (a conflict included); `text` is `<filename>: <reason>`.
    pub fn failed(&mut self, text: &str) {
        self.failed.push(text.to_string());
    }

    /// Nothing recorded.
    pub fn is_empty(&self) -> bool {
        self.completed.is_empty() && self.failed.is_empty()
    }

    /// The `(title, body)` notifications for the batch, completions first,
    /// and starts a new batch:
    ///
    /// | recorded | title | body |
    /// |---|---|---|
    /// | one completion | `Transfer complete` | the landed name |
    /// | n > 1 completions | `Transfer complete` | `<n> files transferred` |
    /// | one failure | `Transfer failed` | `<filename>: <reason>` |
    /// | n > 1 failures | `Transfer failed` | `<n> files failed` |
    ///
    /// Nothing recorded gives no notification.
    pub fn take_notifications(&mut self) -> Vec<(String, String)> {
        let completed = std::mem::take(&mut self.completed);
        let failed = std::mem::take(&mut self.failed);
        let mut notifications = Vec::new();
        match completed.len() {
            0 => {}
            1 => notifications.push(("Transfer complete".to_string(), completed[0].clone())),
            count => notifications.push(("Transfer complete".to_string(), format!("{count} files transferred"))),
        }
        match failed.len() {
            0 => {}
            1 => notifications.push(("Transfer failed".to_string(), failed[0].clone())),
            count => notifications.push(("Transfer failed".to_string(), format!("{count} files failed"))),
        }
        notifications
    }
}
