//! Test support for the transfer acceptance tests.
//!
//! - [`ManualClock`]: the clock every transfer component reads, moved by hand.
//! - [`nas`]: an in-memory NAS behind the real SFTP backend and pool
//!   (the Rust twin of `electron/transfer/contract-harness.js`'s fake NAS),
//!   with failure injection.
//! - [`harness`]: the engine built the way the app builds it, over the real
//!   queue file in a temp folder, the fake NAS and a fake Recycle Bin.
//! - [`scripted`]: an in-memory queue and a scripted backend for the tests
//!   that pin the engine alone.
//! - [`pool_fake`]: scripted SSH links for the connection pool tests.
//!
//! Real time is used only to let spawned tasks and file I/O run (short
//! sleeps); every deadline the code under test measures is on the manual
//! clock.
#![allow(dead_code)]

pub mod harness;
pub mod nas;
pub mod pool_fake;
pub mod scripted;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::Clock;

/// 2026-12-01 in epoch milliseconds: any fixed instant will do.
pub const START_MS: i64 = 1_796_000_000_000;

/// A clock the test moves by hand.
pub struct ManualClock {
    now: AtomicI64,
}

impl ManualClock {
    pub fn new() -> Arc<ManualClock> {
        Arc::new(ManualClock { now: AtomicI64::new(START_MS) })
    }

    pub fn advance(&self, milliseconds: i64) {
        self.now.fetch_add(milliseconds, Ordering::SeqCst);
    }

    pub fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.now()
    }
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Lets a script running inside a backend report progress without borrowing
/// the callback the engine passed: the steps are queued and forwarded by
/// [`drive_with_progress`] while the script runs.
#[derive(Clone, Default)]
pub struct ProgressSink {
    steps: Arc<Mutex<Vec<(u64, u64)>>>,
    wake: Arc<Notify>,
}

impl ProgressSink {
    pub fn emit(&self, done: u64, total: u64) {
        self.steps.lock().unwrap().push((done, total));
        self.wake.notify_one();
    }

    fn drain(&self, on_progress: &(dyn Fn(u64, u64) + Send + Sync)) {
        let steps: Vec<(u64, u64)> = std::mem::take(&mut *self.steps.lock().unwrap());
        for (done, total) in steps {
            on_progress(done, total);
        }
    }
}

/// Runs `work` (given a [`ProgressSink`]) and forwards what it reports to
/// `on_progress` as it happens.
pub async fn drive_with_progress<T, Work, Fut>(
    on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    work: Work,
) -> T
where
    Work: FnOnce(ProgressSink) -> Fut,
    Fut: Future<Output = T>,
{
    let sink = ProgressSink::default();
    let future = work(sink.clone());
    tokio::pin!(future);
    let outcome = loop {
        tokio::select! {
            result = &mut future => break result,
            _ = sink.wake.notified() => sink.drain(on_progress),
        }
    };
    sink.drain(on_progress);
    outcome
}

/// Error shorthands the scenarios read like the JS ones.
pub fn os_error(code: &str) -> TransferError {
    TransferError::os(code, code)
}

pub fn os_error_with(code: &str, message: &str) -> TransferError {
    TransferError::os(code, message)
}

/// Waits a little real time so spawned tasks and file I/O can run.
pub async fn real_sleep(milliseconds: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(milliseconds)).await;
}
