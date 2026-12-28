//! How the watcher's detected files reach the engine: the transfer engine's
//! implementation of [`FileReadySink`] and of the watcher hub's
//! already-transferred check, replacing the log-only
//! [`crate::watcher::service::PendingEngineSink`]
//! (`makeFileDetectedCallback` in `electron/main.js`).

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use crate::desktop::logger::LogLevel;
use crate::watcher::hub::AlreadyTransferred;
use crate::watcher::service::{ConnectionFn, FileReady, FileReadySink};

use super::queue::{EnqueueOptions, JobQueue, QueueStore};
use super::LogFn;

/// Reads the size of a local file; `None` when it cannot be read.
pub type FileSizeFn = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What the sink does besides queueing: tell the renderer and wake the engine.
pub struct SinkHooks {
    /// Pushes `{ type: "added", jobId }` as `queue:updated`.
    pub announce_added: Arc<dyn Fn(&str) + Send + Sync>,
    /// Starts the engine if it is not running (idempotent).
    pub start_engine: Arc<dyn Fn() + Send + Sync>,
    /// The size of a local file, `None` when it cannot be read.
    pub file_size: FileSizeFn,
}

/// Queues what the watcher detects.
///
/// For each [`FileReady`]: the connection record is read fresh; an unknown
/// connection logs `File detected for unknown connection <id> — skipping` and
/// queues nothing. During the initial scan (`initial`), a file that
/// [`JobQueue::should_skip_on_rescan`] knows is skipped silently. Anything
/// else is queued with `rel_path` as the watcher computed it, the
/// connection's `operation`, the file's size and the connection id, then
/// announced and the engine started.
///
/// The remote-exists shortcut of the Electron handler (skip a scanned file the
/// remote already holds, on connections that keep their local files) is not
/// part of this sink; it needs a remote checker and is a separate step.
pub struct EngineSink {
    queue: Arc<JobQueue>,
    connection: ConnectionFn,
    hooks: SinkHooks,
    log: LogFn,
}

impl EngineSink {
    pub fn new(queue: Arc<JobQueue>, connection: ConnectionFn, hooks: SinkHooks, log: LogFn) -> EngineSink {
        EngineSink { queue, connection, hooks, log }
    }
}

impl FileReadySink for EngineSink {
    fn file_ready(&mut self, file: FileReady) {
        let Some(connection) = (self.connection)(&file.connection_id) else {
            (self.log)(LogLevel::Warn, &format!("File detected for unknown connection {} \u{2014} skipping", file.connection_id));
            return;
        };
        let source = file.path.to_string_lossy().into_owned();
        if file.initial && self.queue.should_skip_on_rescan(&source, Some(&file.connection_id)) {
            return;
        }
        let job_id = self.queue.enqueue(
            &source,
            EnqueueOptions {
                rel_path: Some(file.rel_path),
                operation: connection.get("operation").and_then(Value::as_str).map(str::to_string),
                connection_id: Some(file.connection_id),
                size: (self.hooks.file_size)(&file.path),
                remote_dest: None,
            },
        );
        (self.hooks.announce_added)(&job_id);
        (self.hooks.start_engine)();
    }
}

/// The hub's already-transferred check for the initial scan: true when
/// [`JobQueue::should_skip_on_rescan`] says the file (this path, this
/// connection) is queued, running, done, or was cleared after completing.
pub fn already_transferred(queue: Arc<JobQueue>) -> AlreadyTransferred {
    Arc::new(move |connection_id: &str, path: &Path| queue.should_skip_on_rescan(&path.to_string_lossy(), Some(connection_id)))
}
