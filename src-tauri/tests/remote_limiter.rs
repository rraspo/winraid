//! Acceptance tests for the per-connection SSH channel limiter, mirroring
//! `electron/limiter.test.js`, plus the per-connection registry and a
//! dropped task freeing its slot.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use winraid_lib::remote::limiter::{ChannelLimiter, ChannelLimiters, SIZE_SLOTS};

async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
}

#[test]
fn the_size_scan_holds_at_most_four_channels() {
    assert_eq!(SIZE_SLOTS, 4);
}

// 'never runs more than the slot count at once'
#[tokio::test]
async fn never_runs_more_than_the_slot_count_at_once() {
    let limiter = Arc::new(ChannelLimiter::new(2));
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let gates: Vec<Arc<Notify>> = (0..3).map(|_| Arc::new(Notify::new())).collect();

    let tasks: Vec<_> = gates
        .iter()
        .enumerate()
        .map(|(index, gate)| {
            let (limiter, running, peak, gate) = (limiter.clone(), running.clone(), peak.clone(), gate.clone());
            tokio::spawn(async move {
                limiter
                    .run(async {
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        gate.notified().await;
                        running.fetch_sub(1, Ordering::SeqCst);
                        index
                    })
                    .await
            })
        })
        .collect();

    settle().await;
    assert_eq!(running.load(Ordering::SeqCst), 2);
    gates[0].notify_one();
    settle().await;
    assert_eq!(running.load(Ordering::SeqCst), 2);
    gates[1].notify_one();
    gates[2].notify_one();

    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }
    assert_eq!(results, [0, 1, 2]);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}

// 'frees the slot when a task rejects'
#[tokio::test]
async fn frees_the_slot_when_a_task_fails() {
    let limiter = ChannelLimiter::new(1);
    let failing: Result<(), String> = limiter.run(async { Err("boom".to_string()) }).await;
    assert_eq!(failing, Err("boom".to_string()));
    let next = tokio::time::timeout(Duration::from_secs(5), limiter.run(async { "ran" })).await;
    assert_eq!(next, Ok("ran"));
}

// 'shares slots across independent callers of the same limiter'
#[tokio::test]
async fn shares_slots_across_independent_callers_of_the_same_limiter() {
    let limiter = Arc::new(ChannelLimiter::new(1));
    let gate = Arc::new(Notify::new());
    let second_started = Arc::new(AtomicBool::new(false));

    let first = {
        let (limiter, gate) = (limiter.clone(), gate.clone());
        tokio::spawn(async move { limiter.run(async move { gate.notified().await }).await })
    };
    settle().await;
    let second = {
        let (limiter, started) = (limiter.clone(), second_started.clone());
        tokio::spawn(async move { limiter.run(async move { started.store(true, Ordering::SeqCst) }).await })
    };
    settle().await;
    assert!(!second_started.load(Ordering::SeqCst));
    gate.notify_one();
    first.await.unwrap();
    second.await.unwrap();
    assert!(second_started.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------------------
// Beyond the vitest suite
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dropped_task_frees_its_slot() {
    let limiter = Arc::new(ChannelLimiter::new(1));
    let held = {
        let limiter = limiter.clone();
        tokio::spawn(async move { limiter.run(std::future::pending::<()>()).await })
    };
    settle().await;
    held.abort();
    let _ = held.await;
    let next = tokio::time::timeout(Duration::from_secs(5), limiter.run(async { 7 })).await;
    assert_eq!(next, Ok(7));
}

#[tokio::test]
async fn waiting_tasks_start_in_arrival_order() {
    let limiter = Arc::new(ChannelLimiter::new(1));
    let gate = Arc::new(Notify::new());
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let holder = {
        let (limiter, gate) = (limiter.clone(), gate.clone());
        tokio::spawn(async move { limiter.run(async move { gate.notified().await }).await })
    };
    settle().await;
    let mut waiters = Vec::new();
    for index in 0..5 {
        let (limiter, order) = (limiter.clone(), order.clone());
        waiters.push(tokio::spawn(async move { limiter.run(async move { order.lock().unwrap().push(index) }).await }));
        settle().await;
    }
    gate.notify_one();
    holder.await.unwrap();
    for waiter in waiters {
        waiter.await.unwrap();
    }
    assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3, 4]);
}

#[test]
fn a_limiter_has_at_least_one_slot() {
    assert_eq!(ChannelLimiter::new(3).slots(), 3);
    assert_eq!(ChannelLimiter::new(0).slots(), 1);
}

#[test]
fn each_connection_gets_its_own_limiter_and_keeps_it() {
    let limiters = ChannelLimiters::new(SIZE_SLOTS);
    let first = limiters.for_connection("conn-1");
    assert!(Arc::ptr_eq(&first, &limiters.for_connection("conn-1")));
    assert!(!Arc::ptr_eq(&first, &limiters.for_connection("conn-2")));
    assert_eq!(first.slots(), SIZE_SLOTS);
}

#[test]
fn forgetting_a_connection_gives_it_a_fresh_limiter_next_time() {
    let limiters = ChannelLimiters::new(2);
    let before = limiters.for_connection("conn-1");
    limiters.forget("conn-1");
    let after = limiters.for_connection("conn-1");
    assert!(!Arc::ptr_eq(&before, &after));
    limiters.forget("never-seen");
}

#[tokio::test]
async fn two_connections_never_share_slots() {
    let limiters = ChannelLimiters::new(1);
    let gate = Arc::new(Notify::new());
    let holder = {
        let (limiter, gate) = (limiters.for_connection("conn-1"), gate.clone());
        tokio::spawn(async move { limiter.run(async move { gate.notified().await }).await })
    };
    settle().await;
    let other = tokio::time::timeout(Duration::from_secs(5), limiters.for_connection("conn-2").run(async { "free" })).await;
    assert_eq!(other, Ok("free"));
    gate.notify_one();
    holder.await.unwrap();
}
