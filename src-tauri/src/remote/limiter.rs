//! Keeping SSH channel use per connection under sshd's `MaxSessions` (10 by
//! default): the SFTP channel, browsing, overlapping scans and drills all
//! count. One limiter per connection, shared by everything that opens
//! channels on it. Mirrors `electron/limiter.js` and the per-connection
//! `_sizeLimiter` map in `electron/main.js`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use tokio::sync::Semaphore;

/// Exec channels the size scan may hold at once on one connection
/// (`_SIZE_SLOTS`).
pub const SIZE_SLOTS: usize = 4;

/// A counting semaphore (`createLimiter`): at most `slots` tasks run at once,
/// the rest wait in arrival order. A slot is held until the task's future
/// completes, whatever it returns, or is dropped.
pub struct ChannelLimiter {
    slots: usize,
    // tokio's semaphore hands out permits in arrival order.
    semaphore: Semaphore,
}

impl ChannelLimiter {
    /// A limiter with `slots` slots (at least 1).
    pub fn new(slots: usize) -> ChannelLimiter {
        let slots = slots.max(1);
        ChannelLimiter { slots, semaphore: Semaphore::new(slots) }
    }

    /// How many tasks may run at once.
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// Waits for a slot, runs `task` to completion and returns its output,
    /// releasing the slot afterwards (also when the returned future is
    /// dropped mid-way).
    pub async fn run<F, T>(&self, task: F) -> T
    where
        F: Future<Output = T>,
    {
        // The semaphore is never closed, so acquiring cannot fail.
        let _permit = self.semaphore.acquire().await.expect("limiter semaphore is never closed");
        task.await
    }
}

/// One [`ChannelLimiter`] per connection id, created on first use with the
/// registry's slot count.
pub struct ChannelLimiters {
    slots: usize,
    by_connection: Mutex<HashMap<String, Arc<ChannelLimiter>>>,
}

impl ChannelLimiters {
    pub fn new(slots: usize) -> ChannelLimiters {
        ChannelLimiters { slots, by_connection: Mutex::new(HashMap::new()) }
    }

    /// The connection's limiter: the same one for every call with the same
    /// id, a distinct one per id.
    pub fn for_connection(&self, connection_id: &str) -> Arc<ChannelLimiter> {
        let mut map = self.by_connection.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(connection_id.to_string()).or_insert_with(|| Arc::new(ChannelLimiter::new(self.slots))).clone()
    }

    /// Drops a connection's limiter (its connection was closed or deleted);
    /// the next [`ChannelLimiters::for_connection`] creates a fresh one.
    /// Tasks already holding the old limiter keep it.
    pub fn forget(&self, connection_id: &str) {
        self.by_connection.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(connection_id);
    }
}
