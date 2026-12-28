//! The transfer engine and the queue it drains, ported from
//! `electron/transfer/*`, `electron/queue.js`, `electron/queue-data.js`,
//! `electron/backends/*` and the queue/activity handlers of
//! `electron/main.js`.
//!
//! Layout:
//!
//! - [`queue`] / [`queue_data`]: the persisted job store (`queue.json`), shared
//!   byte for byte with the Electron build while both exist.
//! - [`engine`]: scheduling, retry/backoff, cancellation, the delete-local
//!   follow-up. Generic over a [`backend::BackendFactory`] and a [`Clock`], so
//!   the contract suite runs without a network and without real time.
//! - [`backend`], [`sftp`], [`smb`]: the protocol clients behind the engine.
//! - [`pool`]: the SSH connections the engine keeps open between jobs.
//! - [`feed`], [`notifications`], [`activity`]: what the engine tells the
//!   renderer, the desktop and the Activity screen.
//! - [`commands`]: the `queue:` and `activity:` commands and events the
//!   renderer uses, and [`sink`]: how detected files reach the engine.
//!
//! Time. Nothing in this module reads the system clock or starts a timer by
//! itself: the engine, the pool and the queue read [`Clock::now_ms`], and the
//! host calls [`engine::Engine::poll`] every [`engine::POLL_INTERVAL_MS`] and
//! [`queue::JobQueue::persist_due`] while the app runs
//! ([`engine::spawn_ticker`] drives both in the app, from [`runtime`]). A test
//! moves a fake clock and calls the same two methods.

pub mod activity;
pub mod backend;
pub mod commands;
pub mod concurrency;
pub mod duplicate_names;
pub mod engine;
pub mod errors;
pub mod feed;
pub mod local_delete;
pub mod notifications;
pub mod pool;
pub mod queue;
pub mod queue_data;
pub mod sftp;
pub mod sink;
pub mod runtime;
pub mod smb;

/// Writes one log line.
pub type LogFn = std::sync::Arc<dyn Fn(crate::desktop::logger::LogLevel, &str) + Send + Sync>;

/// Where the engine, the pool and the queue read the current time from.
pub trait Clock: Send + Sync {
    /// Milliseconds since the Unix epoch (what `Date.now()` returns).
    fn now_ms(&self) -> i64;
}

/// The machine's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
    }
}
