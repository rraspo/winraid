//! The browse pool: one shared session per connection id, as `_sftpPool` in
//! `electron/main.js` keeps one ssh2 client per connection for the remote
//! browser. A session is closed once it has gone unused for the idle TTL
//! (30 s in production); every use touches it. Concurrent calls for a
//! connection that is not connected yet share one handshake, and its outcome:
//! a failed connect fails every caller that waited on it without each one
//! retrying in turn. The pool also caches whether the connection can run
//! server-side commands, learned from the first listing.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::OnceCell;
use tokio::time::Instant;

/// Idle time after which a pooled session is closed (`SFTP_POOL_TTL`).
pub const POOL_TTL: Duration = Duration::from_secs(30);

/// Makes and closes the sessions the pool holds.
pub trait Connector: Send + Sync + 'static {
    type Session: Send + Sync + 'static;

    /// Connects for `connection_id`; the error is a message for the log.
    fn connect(&self, connection_id: &str) -> impl Future<Output = Result<Arc<Self::Session>, String>> + Send;

    /// True when the session's connection has dropped and it must not be
    /// handed out again.
    fn is_closed(session: &Self::Session) -> bool;

    /// Hangs a session up once nobody holds it any more.
    fn close(session: Self::Session) -> impl Future<Output = ()> + Send;
}

type Attempt<S> = Arc<OnceCell<Result<Arc<S>, String>>>;

struct Entry<S> {
    session: Arc<S>,
    generation: u64,
    last_used: Instant,
    exec_capable: Option<bool>,
}

struct State<S> {
    entries: HashMap<String, Entry<S>>,
    attempts: HashMap<String, Attempt<S>>,
    next_generation: u64,
}

pub struct BrowsePool<C: Connector> {
    connector: C,
    ttl: Duration,
    state: Mutex<State<C::Session>>,
}

impl<C: Connector> BrowsePool<C> {
    pub fn new(connector: C, ttl: Duration) -> Arc<BrowsePool<C>> {
        Arc::new(BrowsePool {
            connector,
            ttl,
            state: Mutex::new(State { entries: HashMap::new(), attempts: HashMap::new(), next_generation: 0 }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State<C::Session>> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The pooled session, connecting first when there is none (or the one
    /// there has dropped). Touches it.
    pub async fn get(self: &Arc<Self>, connection_id: &str) -> Result<Arc<C::Session>, String> {
        let attempt = {
            let mut state = self.state();
            if let Some(entry) = state.entries.get_mut(connection_id) {
                if !C::is_closed(&entry.session) {
                    entry.last_used = Instant::now();
                    return Ok(entry.session.clone());
                }
                state.entries.remove(connection_id);
            }
            state.attempts.entry(connection_id.to_string()).or_default().clone()
        };

        let outcome = attempt.get_or_init(|| self.connector.connect(connection_id)).await.clone();

        let mut state = self.state();
        // The first caller back files the outcome; the rest find it filed.
        if state.attempts.get(connection_id).is_some_and(|current| Arc::ptr_eq(current, &attempt)) {
            state.attempts.remove(connection_id);
            if let Ok(session) = &outcome {
                state.next_generation += 1;
                let generation = state.next_generation;
                state.entries.insert(
                    connection_id.to_string(),
                    Entry { session: session.clone(), generation, last_used: Instant::now(), exec_capable: None },
                );
                drop(state);
                self.spawn_reaper(connection_id.to_string(), generation);
            }
        } else if let Some(entry) = state.entries.get_mut(connection_id) {
            entry.last_used = Instant::now();
        }
        outcome
    }

    /// Restarts the idle clock of a pooled session (`_poolTouch`).
    pub fn touch(&self, connection_id: &str) {
        if let Some(entry) = self.state().entries.get_mut(connection_id) {
            entry.last_used = Instant::now();
        }
    }

    /// Whether the connection can run server-side commands: `None` until a
    /// listing or tree walk has found out, and after the session is gone.
    pub fn exec_capable(&self, connection_id: &str) -> Option<bool> {
        self.state().entries.get(connection_id).and_then(|entry| entry.exec_capable)
    }

    /// Records what a listing learned about exec (`poolEntry.execCapable = ...`).
    pub fn set_exec_capable(&self, connection_id: &str, capable: bool) {
        if let Some(entry) = self.state().entries.get_mut(connection_id) {
            entry.exec_capable = Some(capable);
        }
    }

    /// Drops every pooled session, so the next call connects with the
    /// connection settings as they are now. A session still in use elsewhere
    /// (a running download) stays open until that use ends.
    pub fn clear(&self) {
        let removed: Vec<Entry<C::Session>> = self.state().entries.drain().map(|(_, entry)| entry).collect();
        for entry in removed {
            Self::release(entry.session);
        }
    }

    /// Hangs up a session nobody else holds. Off a runtime (a synchronous
    /// command clearing the pool) the session is simply dropped, which closes
    /// its connection without the courtesy disconnect.
    fn release(session: Arc<C::Session>) {
        if let Some(session) = Arc::into_inner(session) {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(C::close(session));
            }
        }
    }

    fn spawn_reaper(self: &Arc<Self>, connection_id: String, generation: u64) {
        let pool: Weak<Self> = Arc::downgrade(self);
        let ttl = self.ttl;
        tokio::spawn(async move {
            let mut deadline = Instant::now() + ttl;
            loop {
                tokio::time::sleep_until(deadline).await;
                let Some(pool) = pool.upgrade() else { return };
                let mut state = pool.state();
                let Some(entry) = state.entries.get(&connection_id) else { return };
                if entry.generation != generation {
                    return;
                }
                let idle_until = entry.last_used + ttl;
                if idle_until > Instant::now() && !C::is_closed(&entry.session) {
                    deadline = idle_until;
                    continue;
                }
                let entry = state.entries.remove(&connection_id);
                drop(state);
                if let Some(entry) = entry {
                    Self::release(entry.session);
                }
                return;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Debug)]
    struct FakeSession {
        closed: AtomicBool,
    }

    struct FakeConnector {
        connects: Arc<AtomicUsize>,
        fail: bool,
        delay: Duration,
    }

    impl Connector for FakeConnector {
        type Session = FakeSession;

        async fn connect(&self, _connection_id: &str) -> Result<Arc<FakeSession>, String> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            if self.fail {
                Err("connection refused".to_string())
            } else {
                Ok(Arc::new(FakeSession { closed: AtomicBool::new(false) }))
            }
        }

        fn is_closed(session: &FakeSession) -> bool {
            session.closed.load(Ordering::SeqCst)
        }

        async fn close(_session: FakeSession) {}
    }

    fn pool(fail: bool, delay: Duration, ttl: Duration) -> (Arc<BrowsePool<FakeConnector>>, Arc<AtomicUsize>) {
        let connects = Arc::new(AtomicUsize::new(0));
        let connector = FakeConnector { connects: connects.clone(), fail, delay };
        (BrowsePool::new(connector, ttl), connects)
    }

    #[tokio::test]
    async fn concurrent_calls_share_one_handshake() {
        let (pool, connects) = pool(false, Duration::from_millis(50), POOL_TTL);
        let (first, second) = tokio::join!(pool.get("c1"), pool.get("c1"));
        assert!(Arc::ptr_eq(&first.unwrap(), &second.unwrap()));
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        pool.get("c1").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_handshake_fails_every_waiter_once_and_is_not_cached() {
        let (pool, connects) = pool(true, Duration::from_millis(50), POOL_TTL);
        let (first, second) = tokio::join!(pool.get("c1"), pool.get("c1"));
        assert_eq!(first.unwrap_err(), "connection refused");
        assert_eq!(second.unwrap_err(), "connection refused");
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        assert!(pool.get("c1").await.is_err());
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_idle_session_is_dropped_after_the_ttl_and_a_touched_one_is_kept() {
        let (pool, connects) = pool(false, Duration::ZERO, Duration::from_millis(150));
        pool.get("c1").await.unwrap();
        pool.set_exec_capable("c1", true);
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(80)).await;
            pool.touch("c1");
        }
        assert_eq!(pool.exec_capable("c1"), Some(true));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pool.exec_capable("c1"), None);
        pool.get("c1").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_dropped_connection_is_replaced_on_the_next_call() {
        let (pool, connects) = pool(false, Duration::ZERO, POOL_TTL);
        let session = pool.get("c1").await.unwrap();
        session.closed.store(true, Ordering::SeqCst);
        let replacement = pool.get("c1").await.unwrap();
        assert!(!Arc::ptr_eq(&session, &replacement));
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn clear_makes_the_next_call_connect_again() {
        let (pool, connects) = pool(false, Duration::ZERO, POOL_TTL);
        pool.get("c1").await.unwrap();
        pool.clear();
        pool.get("c1").await.unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }
}
