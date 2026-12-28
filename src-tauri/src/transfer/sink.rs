//! How the watcher's detected files reach the engine: the transfer engine's
//! implementation of [`FileReadySink`] and of the watcher hub's
//! already-transferred check, replacing the log-only
//! [`crate::watcher::service::PendingEngineSink`]
//! (`makeFileDetectedCallback` in `electron/main.js`).

use std::path::Path;
use std::sync::Arc;

use crate::watcher::hub::AlreadyTransferred;
use crate::watcher::service::{ConnectionFn, FileReady, FileReadySink};

use super::queue::JobQueue;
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
    _queue: Arc<JobQueue>,
    _connection: ConnectionFn,
    _hooks: SinkHooks,
    _log: LogFn,
}

impl EngineSink {
    pub fn new(queue: Arc<JobQueue>, connection: ConnectionFn, hooks: SinkHooks, log: LogFn) -> EngineSink {
        EngineSink { _queue: queue, _connection: connection, _hooks: hooks, _log: log }
    }
}

impl FileReadySink for EngineSink {
    fn file_ready(&mut self, _file: FileReady) {
        todo!("EngineSink::file_ready")
    }
}

/// The hub's already-transferred check for the initial scan: true when
/// [`JobQueue::should_skip_on_rescan`] says the file (this path, this
/// connection) is queued, running, done, or was cleared after completing.
pub fn already_transferred(_queue: Arc<JobQueue>) -> AlreadyTransferred {
    todo!("already_transferred")
}
