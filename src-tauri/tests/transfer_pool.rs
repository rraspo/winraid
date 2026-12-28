//! The transfer connection pool: the Rust twin of
//! `electron/transfer/connection-pool.test.js`, same scenarios, same names (in
//! snake_case). The links are scripted (`transfer_common::pool_fake`); idle
//! time runs on the manual clock.
//!
//! `connection_signature` is pinned here too, because the pool and the SFTP
//! backend must agree on what "the settings changed" means.

mod transfer_common;

use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use transfer_common::pool_fake::*;
use transfer_common::*;
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::pool::{connection_signature, ConnectionPool, Lease, IDLE_CLOSE_MS};

type TestPool = Arc<ConnectionPool<SharedOpener>>;

fn pool_with(opener: &Arc<ScriptedOpener>, idle_ms: i64) -> (TestPool, Arc<ManualClock>) {
    let clock = ManualClock::new();
    (ConnectionPool::new(SharedOpener(opener.clone()), clock.clone(), idle_ms), clock)
}

async fn acquire(pool: &TestPool, key: &str, signature: &str) -> Lease<ScriptedLink> {
    pool.acquire(key, signature, &target("nas.local")).await.unwrap_or_else(|error| panic!("acquire failed: {error}"))
}

/// Whether the lease's lost future is still unresolved.
async fn still_pending(lease: &Lease<ScriptedLink>) -> bool {
    tokio::time::timeout(Duration::from_millis(40), lease.lost()).await.is_err()
}

#[tokio::test]
async fn opens_one_connection_per_key_and_hands_its_session_out_again_after_release() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let first = acquire(&pool, "conn-1", "sig").await;
    let first_channel = first.channel().clone();
    first.release();
    let second = acquire(&pool, "conn-1", "sig").await;

    assert_eq!(opener.open_count(), 1);
    assert!(Arc::ptr_eq(second.channel(), &first_channel));
    assert_eq!(pool.size(), 1);
}

#[tokio::test]
async fn gives_every_lease_on_a_connection_the_same_shared_object_and_a_new_connection_a_fresh_one() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let first = acquire(&pool, "conn-1", "sig").await;
    let beside = acquire(&pool, "conn-1", "sig").await;
    first.shared().known_dirs.lock().unwrap().insert("/seen".to_string());

    assert!(Arc::ptr_eq(&beside.shared(), &first.shared()));
    first.release();
    beside.release();
    opener.link(1).close_by_server();
    let fresh = acquire(&pool, "conn-1", "sig").await;
    assert!(fresh.shared().known_dirs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn never_shares_a_connection_between_two_keys() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let one = acquire(&pool, "conn-1", "sig").await;
    let two = acquire(&pool, "conn-2", "sig").await;

    assert_eq!(opener.open_count(), 2);
    assert_ne!(two.channel().link_id, one.channel().link_id);
}

#[tokio::test]
async fn gives_leases_held_at_once_a_session_each_over_the_one_connection() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let first = acquire(&pool, "conn-1", "sig").await;
    let second = acquire(&pool, "conn-1", "sig").await;
    let third = acquire(&pool, "conn-1", "sig").await;

    assert_eq!(opener.open_count(), 1);
    assert!(!Arc::ptr_eq(first.channel(), second.channel()));
    assert!(!Arc::ptr_eq(second.channel(), third.channel()));
    assert!(!Arc::ptr_eq(first.channel(), third.channel()));
    assert_eq!([first.channel().link_id, second.channel().link_id, third.channel().link_id], [1, 1, 1]);
}

#[tokio::test]
async fn makes_acquires_that_arrive_during_a_handshake_share_it_so_a_failure_dials_once_and_reaches_them_all() {
    let opener = ScriptedOpener::new();
    opener.slow_handshake(30);
    opener.fail_with(os_error_with("ECONNREFUSED", "connect ECONNREFUSED"));
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let remote = target("nas.local");

    let (one, two, three) = tokio::join!(
        pool.acquire("conn-1", "sig", &remote),
        pool.acquire("conn-1", "sig", &remote),
        pool.acquire("conn-1", "sig", &remote)
    );

    assert_eq!(opener.open_count(), 1);
    for outcome in [one, two, three] {
        let error = outcome.err().expect("every waiter fails");
        assert_eq!(error.code.as_deref(), Some("ECONNREFUSED"));
    }
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn closes_a_discarded_leases_session_and_keeps_the_connection_for_the_next_lease() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let lease = acquire(&pool, "conn-1", "sig").await;
    let discarded = lease.channel().clone();
    lease.discard();
    assert_eq!(discarded.closed_count(), 1);
    assert_eq!(opener.link(1).ended_count(), 0);

    let next = acquire(&pool, "conn-1", "sig").await;
    assert_eq!(opener.open_count(), 1);
    assert!(!Arc::ptr_eq(next.channel(), &discarded));
}

#[tokio::test]
async fn never_hands_a_retired_connection_out_again_and_ends_it_once_its_last_lease_ends() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let broken = acquire(&pool, "conn-1", "sig").await;
    let beside = acquire(&pool, "conn-1", "sig").await;

    broken.retire();
    assert_eq!(opener.link(1).ended_count(), 0, "the job beside it is not cut off");
    let fresh = acquire(&pool, "conn-1", "sig").await;
    assert_eq!(fresh.channel().link_id, 2);

    beside.release();
    assert_eq!(opener.link(1).ended_count(), 1);
}

#[tokio::test]
async fn ignores_a_second_release_discard_or_retire_of_the_same_lease() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let lease = acquire(&pool, "conn-1", "sig").await;
    let channel = lease.channel().clone();
    lease.discard();
    lease.discard();
    lease.retire();
    lease.release();

    assert_eq!(channel.closed_count(), 1);
    assert_eq!(opener.link(1).ended_count(), 0);
}

#[tokio::test]
async fn replaces_an_idle_connection_the_server_closed() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "sig").await.release();

    opener.link(1).close_by_server();
    assert_eq!(pool.size(), 0);

    let lease = acquire(&pool, "conn-1", "sig").await;
    assert_eq!(lease.channel().link_id, 2);
}

#[tokio::test]
async fn replaces_an_idle_connection_that_reported_an_error() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "sig").await.release();

    opener.link(1).fail("read ECONNRESET");

    let lease = acquire(&pool, "conn-1", "sig").await;
    assert_eq!(lease.channel().link_id, 2);
}

#[tokio::test]
async fn does_not_keep_a_connection_the_server_closed_while_it_was_leased_even_when_released() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let lease = acquire(&pool, "conn-1", "sig").await;

    opener.link(1).close_by_server();
    lease.release();

    assert_eq!(pool.size(), 0);
    assert_eq!(acquire(&pool, "conn-1", "sig").await.channel().link_id, 2);
}

#[tokio::test]
async fn opens_a_new_connection_when_the_settings_changed_ending_the_old_one() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "old-password").await.release();

    let lease = acquire(&pool, "conn-1", "new-password").await;

    assert_eq!(opener.link(1).ended_count(), 1);
    assert_eq!(lease.channel().link_id, 2);
}

#[tokio::test]
async fn lets_a_lease_on_the_old_settings_finish_before_ending_that_connection() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let old = acquire(&pool, "conn-1", "old-password").await;

    let lease = acquire(&pool, "conn-1", "new-password").await;
    assert_eq!(lease.channel().link_id, 2);
    assert_eq!(opener.link(1).ended_count(), 0);

    old.release();
    assert_eq!(opener.link(1).ended_count(), 1);
}

#[tokio::test]
async fn propagates_a_failed_open_keeps_nothing_and_lets_the_next_acquire_try_again() {
    let opener = ScriptedOpener::new();
    opener.fail_with(TransferError::message("All configured authentication methods failed"));
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let error = pool.acquire("conn-1", "sig", &target("nas.local")).await.err().expect("the open fails");
    assert!(error.message.contains("authentication methods failed"));
    assert_eq!(pool.size(), 0);

    opener.stop_failing();
    let lease = acquire(&pool, "conn-1", "sig").await;
    assert_eq!(lease.channel().link_id, 1);
}

#[tokio::test]
async fn propagates_a_session_that_cannot_be_opened_and_keeps_the_connection() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "sig").await.discard();
    opener.link(1).fail_next_channel(TransferError::message("Channel open failure"));

    let error = pool.acquire("conn-1", "sig", &target("nas.local")).await.err().expect("the channel fails");
    assert_eq!(error.message, "Channel open failure");
    let lease = acquire(&pool, "conn-1", "sig").await;

    assert_eq!(lease.channel().link_id, 1);
    assert_eq!(opener.open_count(), 1);
}

// ---------------------------------------------------------------------------
// a connection lost while leased
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_the_lost_promise_of_every_lease_on_it_with_connection_lost_when_the_client_closes() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let first = acquire(&pool, "conn-1", "sig").await;
    let second = acquire(&pool, "conn-1", "sig").await;

    opener.link(1).close_by_server();

    assert_eq!(first.lost().await.message, "Connection lost");
    assert_eq!(second.lost().await.message, "Connection lost");
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn names_the_cause_when_the_client_errors() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let lease = acquire(&pool, "conn-1", "sig").await;

    opener.link(1).fail("read ECONNRESET");

    let lost = lease.lost().await;
    assert_eq!(lost.message, "Connection lost: read ECONNRESET");
    assert_eq!(lost.code.as_deref(), Some("ABORT_ERR"), "a lost connection is a network error");
}

#[tokio::test]
async fn rejects_only_its_own_lease_when_a_session_ends_on_its_own_and_never_reuses_that_session() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let ended = acquire(&pool, "conn-1", "sig").await;
    let beside = acquire(&pool, "conn-1", "sig").await;
    let ended_channel = ended.channel().clone();

    ended_channel.end_by_server();

    assert_eq!(ended.lost().await.message, "Connection lost");
    assert!(still_pending(&beside).await);
    ended.release();
    let next = acquire(&pool, "conn-1", "sig").await;
    assert!(!Arc::ptr_eq(next.channel(), &ended_channel));
}

#[tokio::test]
async fn does_not_reject_a_lease_that_already_ended_nor_the_next_lease_for_a_close_of_the_old_link() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let first = acquire(&pool, "conn-1", "sig").await;
    first.retire();
    let second = acquire(&pool, "conn-1", "sig").await;

    opener.link(1).close_by_server();

    assert!(still_pending(&second).await);
    assert!(still_pending(&first).await);
}

#[tokio::test]
async fn rejects_at_once_when_the_connection_closed_between_the_handshake_and_the_hand_out() {
    let opener = ScriptedOpener::new();
    opener.close_links_when_watched();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);

    let lease = acquire(&pool, "conn-1", "sig").await;

    assert_eq!(lease.lost().await.message, "Connection lost");
}

// ---------------------------------------------------------------------------
// closing idle connections
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ends_a_connection_idle_for_the_idle_period_not_before() {
    let opener = ScriptedOpener::new();
    let (pool, clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "sig").await.release();

    clock.advance(IDLE_CLOSE_MS - 1);
    pool.close_idle();
    assert_eq!(opener.link(1).ended_count(), 0);

    clock.advance(1);
    assert_eq!(pool.close_idle(), 1);
    assert_eq!(opener.link(1).ended_count(), 1);
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn measures_idleness_from_the_last_release_so_steady_use_keeps_it_open() {
    let opener = ScriptedOpener::new();
    let (pool, clock) = pool_with(&opener, 1_000);
    for _ in 0..3 {
        acquire(&pool, "conn-1", "sig").await.release();
        clock.advance(900);
        pool.close_idle();
    }
    assert_eq!(opener.open_count(), 1);
    assert_eq!(opener.link(1).ended_count(), 0);
}

#[tokio::test]
async fn never_ends_a_connection_that_is_leased_however_long_the_job_runs() {
    let opener = ScriptedOpener::new();
    let (pool, clock) = pool_with(&opener, 1_000);
    let lease = acquire(&pool, "conn-1", "sig").await;

    clock.advance(60_000);
    pool.close_idle();
    assert_eq!(opener.link(1).ended_count(), 0);
    lease.release();
    assert_eq!(pool.size(), 1);
}

// ---------------------------------------------------------------------------
// close_all
// ---------------------------------------------------------------------------

#[tokio::test]
async fn close_all_ends_idle_connections_at_once() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    acquire(&pool, "conn-1", "sig").await.release();
    acquire(&pool, "conn-2", "sig").await.release();

    pool.close_all();

    assert_eq!(opener.links().iter().map(|link| link.ended_count()).collect::<Vec<_>>(), vec![1, 1]);
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn close_all_lets_leased_connections_finish_their_jobs_then_ends_them_at_the_last_release() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let first = acquire(&pool, "conn-1", "sig").await;
    let second = acquire(&pool, "conn-1", "sig").await;

    pool.close_all();
    first.release();
    assert_eq!(opener.link(1).ended_count(), 0);

    second.release();
    assert_eq!(opener.link(1).ended_count(), 1);
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn close_all_hands_no_connection_it_retired_to_a_later_acquire() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let leased = acquire(&pool, "conn-1", "sig").await;

    pool.close_all();
    let next = acquire(&pool, "conn-1", "sig").await;

    assert_eq!(next.channel().link_id, 2);
    leased.release();
}

#[tokio::test]
async fn close_all_ends_a_connection_whose_handshake_was_still_running_when_it_was_called() {
    let opener = ScriptedOpener::new();
    opener.slow_handshake(60);
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    let waiting = pool.clone();
    let pending = tokio::spawn(async move { waiting.acquire("conn-1", "sig", &target("nas.local")).await });
    tokio::time::sleep(Duration::from_millis(20)).await;

    pool.close_all();
    let lease = pending.await.unwrap().unwrap_or_else(|error| panic!("{error}"));
    lease.release();

    assert_eq!(opener.link(1).ended_count(), 1);
    assert_eq!(pool.size(), 0);
}

#[tokio::test]
async fn close_all_keeps_connections_opened_after_it_so_a_restarted_engine_reuses_again() {
    let opener = ScriptedOpener::new();
    let (pool, _clock) = pool_with(&opener, IDLE_CLOSE_MS);
    pool.close_all();

    acquire(&pool, "conn-1", "sig").await.release();
    acquire(&pool, "conn-1", "sig").await.release();

    assert_eq!(opener.open_count(), 1);
}

// ---------------------------------------------------------------------------
// the settings fingerprint
// ---------------------------------------------------------------------------

#[test]
fn signs_the_login_as_the_sha256_of_the_json_array_of_its_settings() {
    let mut login = target("nas.local");
    login.key_path = None;
    let expected = format!("{:x}", Sha256::digest(br#"["nas.local",22,"user","secret",""]"#));
    assert_eq!(connection_signature(&login), expected);
}

#[test]
fn signs_a_key_login_with_its_key_path_and_no_password() {
    let mut login = target("nas.local");
    login.password = None;
    login.key_path = Some("/keys/id".to_string());
    let expected = format!("{:x}", Sha256::digest(br#"["nas.local",22,"user","","/keys/id"]"#));
    assert_eq!(connection_signature(&login), expected);
}

#[test]
fn changes_the_signature_when_any_setting_changes() {
    let base = target("nas.local");
    let mut other_port = base.clone();
    other_port.port = 2222;
    let mut other_user = base.clone();
    other_user.username = "other".to_string();
    let mut other_password = base.clone();
    other_password.password = Some("changed".to_string());
    let signatures = [&base, &other_port, &other_user, &other_password, &target("other.local")].map(connection_signature);
    let distinct: std::collections::HashSet<_> = signatures.iter().collect();
    assert_eq!(distinct.len(), 5);
}
