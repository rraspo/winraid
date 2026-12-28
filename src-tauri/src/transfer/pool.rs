//! The SSH connections the transfer engine keeps open between jobs, one per
//! configured connection (`electron/transfer/connection-pool.js`). A
//! handshake per file costs about half a second over a LAN; reusing the link
//! removes it.
//!
//! This pool belongs to the transfer engine alone. The browse pool
//! ([`crate::remote::pool`]) is separate, so a long upload never holds the
//! session a directory listing needs.
//!
//! Several jobs of one configured connection run at once over its single SSH
//! connection, each on its own channel (an SFTP session): an aborted write
//! leaves its channel in an unknown state, and every channel has its own
//! flow-control window.
//!
//! Rules the pool keeps:
//!
//! - One connection per key, opened on the first acquire. Acquires that
//!   arrive while it is being opened wait for that same handshake, so a key
//!   never has two connections and an unreachable NAS is dialled once (a
//!   failed handshake fails every waiter with the same error and keeps
//!   nothing; the next acquire tries again).
//! - Every lease gets a channel of its own. A released channel is handed to
//!   the next lease; a discarded one is closed (its connection stays). A
//!   channel that cannot be opened fails the acquire and keeps the
//!   connection.
//! - A connection is never handed out again once it errored, the server
//!   closed it, a lease retired it or its settings (signature) changed. A
//!   retired connection ends when its last lease ends, so jobs still on it
//!   are not cut off.
//! - A connection that closes or errors makes the [`Lease::lost`] future of
//!   every lease on it resolve with [`TransferError::connection_lost`]
//!   (naming the cause when there is one): a request pending on it may never
//!   get a reply and no job must wait for one. A channel that ends on its own
//!   loses only its own lease and is never reused. A lease that already ended
//!   is not told, and neither is the next lease on a new connection.
//! - A connection that closed between the handshake and the hand-out gives a
//!   lease that is lost at once.
//! - [`ConnectionPool::close_idle`] ends connections with no lease for the
//!   idle period, measured from the last release on the injected clock.
//! - [`ConnectionPool::close_all`] ends idle connections at once and busy
//!   ones when their last lease ends, including one still being opened when
//!   it was called; none is handed out again, but connections opened after it
//!   are reused normally.
//! - Exactly one of release, discard or retire ends a lease; later calls are
//!   ignored.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::{oneshot, watch};

use crate::remote::ssh::SshTarget;

use super::errors::TransferError;
use super::sftp::SftpChannel;
use super::Clock;

/// How long a connection may sit with no lease before it is closed.
pub const IDLE_CLOSE_MS: i64 = 30_000;

/// Called with the cause (when known) when a connection or channel goes away
/// by itself.
pub type LostListener = Box<dyn Fn(Option<String>) + Send + Sync>;

/// One SSH connection.
pub trait Link: Send + Sync + 'static {
    /// The session a job runs on.
    type Channel: SftpChannel + 'static;

    /// Registers the listener told when the connection is closed by the
    /// server (`None`) or fails (`Some(message)`).
    fn on_closed(&self, listener: LostListener);

    /// Opens one channel; `on_lost` is told if that channel ends on its own.
    fn open_channel(&self, on_lost: LostListener) -> impl Future<Output = Result<Arc<Self::Channel>, TransferError>> + Send;

    /// Closes one channel.
    fn close_channel(&self, channel: &Self::Channel);

    /// Ends the connection; further listeners are not told.
    fn end(&self);
}

/// How the pool asks for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkOptions {
    /// Time allowed for the TCP connect, the handshake and the login.
    pub ready_timeout_ms: u64,
    /// Whether a first-seen host key is recorded in the config. The pool
    /// always passes [`LinkOptions::TRANSFERS`]: a transfer must never write
    /// the config (a key already pinned is still enforced).
    pub pin_host_keys: bool,
}

impl LinkOptions {
    /// A 10 s ready timeout and no pinning.
    pub const TRANSFERS: LinkOptions = LinkOptions { ready_timeout_ms: 10_000, pin_host_keys: false };
}

/// Dials connections.
pub trait LinkOpener: Send + Sync + 'static {
    type Link: Link;

    /// Connects and logs in to `target`. Keepalives go out every 10 s and 3
    /// missed ones end the link (so a dead link is noticed). A rejected login
    /// fails with a message containing
    /// `All configured authentication methods failed`.
    fn open(
        &self,
        target: &SshTarget,
        options: &LinkOptions,
    ) -> impl Future<Output = Result<Arc<Self::Link>, TransferError>> + Send;
}

/// What every lease on one connection shares, for as long as the connection
/// lives: what the leases learn about the server.
#[derive(Default)]
pub struct SharedState {
    /// Remote folders this connection has already seen or created, so a batch
    /// into one folder probes it once instead of once per file.
    pub known_dirs: Mutex<HashSet<String>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What a lease waits on: set once, to the error, when the lease is lost.
type LostSender = watch::Sender<Option<TransferError>>;

/// What the channel's own "ended by itself" callback needs to reach.
#[derive(Default)]
struct SlotCell {
    dead: AtomicBool,
    closing: AtomicBool,
    lease: Mutex<Option<Arc<LostSender>>>,
}

/// A channel and what is known about it.
struct Slot<L: Link> {
    channel: Arc<L::Channel>,
    cell: Arc<SlotCell>,
}

struct EntryState<L: Link> {
    /// The server closed it or it failed: never handed out again.
    dead: bool,
    /// `Link::end` was called (or is about to be): no lease may be added.
    ended: bool,
    leases: Vec<(u64, Arc<LostSender>)>,
    idle: Vec<Arc<Slot<L>>>,
    last_used: i64,
}

struct Entry<L: Link> {
    key: String,
    signature: String,
    link: Arc<L>,
    shared: Arc<SharedState>,
    state: Mutex<EntryState<L>>,
}

type HandshakeResult<L> = Result<Arc<Entry<L>>, TransferError>;

/// A handshake in progress. The acquires waiting for it are answered in the
/// order they arrived, so jobs started together continue in the order they
/// were started.
struct Opening<L: Link> {
    signature: String,
    id: u64,
    waiters: Vec<oneshot::Sender<HandshakeResult<L>>>,
}

struct Inner<L: Link> {
    /// The connection the next acquire of each key uses.
    entries: HashMap<String, Arc<Entry<L>>>,
    /// Connections handed out no more, ended at their last lease.
    retiring: Vec<Arc<Entry<L>>>,
    opening: HashMap<String, Opening<L>>,
    /// Bumped by `close_all`; older connections are retired when they open.
    generation: u64,
    next_id: u64,
}

/// The pool's state, shared with the leases and the link listeners. All of it
/// sits behind one lock, taken before any entry's own; no lock is held while
/// a link is told to end or close a channel (the links call their listeners
/// at once).
struct PoolCore<L: Link> {
    inner: Mutex<Inner<L>>,
    clock: Arc<dyn Clock>,
}

fn is_current<L: Link>(inner: &Inner<L>, entry: &Arc<Entry<L>>) -> bool {
    inner.entries.get(&entry.key).is_some_and(|current| Arc::ptr_eq(current, entry))
}

impl<L: Link> PoolCore<L> {
    fn lock(&self) -> MutexGuard<'_, Inner<L>> {
        locked(&self.inner)
    }

    /// Stops handing the connection out; it ends once no lease holds it.
    /// Links to end are pushed on `to_end` for the caller to end unlocked.
    fn retire(inner: &mut Inner<L>, entry: &Arc<Entry<L>>, to_end: &mut Vec<Arc<L>>) {
        if is_current(inner, entry) {
            inner.entries.remove(&entry.key);
        }
        let ends_now = {
            let mut state = locked(&entry.state);
            let idle = state.leases.is_empty();
            if idle && !state.ended {
                state.ended = true;
                state.dead = true;
            }
            idle
        };
        if ends_now {
            Self::finish_end(inner, entry, to_end);
        } else if !inner.retiring.iter().any(|held| Arc::ptr_eq(held, entry)) {
            inner.retiring.push(entry.clone());
        }
    }

    /// The bookkeeping of an entry whose `ended` flag is already set.
    fn finish_end(inner: &mut Inner<L>, entry: &Arc<Entry<L>>, to_end: &mut Vec<Arc<L>>) {
        if is_current(inner, entry) {
            inner.entries.remove(&entry.key);
        }
        inner.retiring.retain(|held| !Arc::ptr_eq(held, entry));
        to_end.push(entry.link.clone());
    }

    /// Ends a retiring connection whose last lease just ended.
    fn end_if_drained(inner: &mut Inner<L>, entry: &Arc<Entry<L>>, to_end: &mut Vec<Arc<L>>) {
        if !inner.retiring.iter().any(|held| Arc::ptr_eq(held, entry)) {
            return;
        }
        let drained = {
            let mut state = locked(&entry.state);
            let drained = state.leases.is_empty() && !state.ended;
            if drained {
                state.ended = true;
                state.dead = true;
            }
            drained
        };
        if drained {
            Self::finish_end(inner, entry, to_end);
        }
    }

    /// The server closed the connection or it failed: forget it at once, so
    /// an idle connection that died is replaced by the next acquire instead of
    /// failing the job handed it, and tell every lease on it.
    fn forget(&self, entry: &Arc<Entry<L>>, cause: Option<String>) {
        let mut inner = self.lock();
        let mut state = locked(&entry.state);
        if state.dead {
            return;
        }
        state.dead = true;
        if is_current(&inner, entry) {
            inner.entries.remove(&entry.key);
        }
        inner.retiring.retain(|held| !Arc::ptr_eq(held, entry));
        let lost = TransferError::connection_lost(cause.as_deref());
        for (_, sender) in &state.leases {
            sender.send_replace(Some(lost.clone()));
        }
    }
}

fn end_links<L: Link>(links: Vec<Arc<L>>) {
    for link in links {
        link.end();
    }
}

/// One job's hold on a channel of a pooled connection.
pub struct Lease<L: Link> {
    core: Arc<PoolCore<L>>,
    entry: Arc<Entry<L>>,
    slot: Arc<Slot<L>>,
    lease_id: u64,
    sender: Arc<LostSender>,
    ended: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Keep,
    Discard,
    Retire,
}

impl<L: Link> Lease<L> {
    /// The channel to run the job on.
    pub fn channel(&self) -> &Arc<L::Channel> {
        &self.slot.channel
    }

    /// The state shared by every lease on this connection.
    pub fn shared(&self) -> Arc<SharedState> {
        self.entry.shared.clone()
    }

    /// Resolves with [`TransferError::connection_lost`] if the connection or
    /// this lease's channel goes away before the lease ends; pending forever
    /// otherwise. Race the work done on the lease against it.
    pub async fn lost(&self) -> TransferError {
        let mut receiver = self.sender.subscribe();
        let lost = receiver.wait_for(|value| value.is_some()).await.ok().and_then(|value| value.clone());
        match lost {
            Some(error) => error,
            None => std::future::pending().await,
        }
    }

    /// Done with the channel: it goes back to the pool for the next lease
    /// (when still usable) and the connection stays open.
    pub fn release(&self) {
        self.settle(Outcome::Keep);
    }

    /// Closes this lease's channel; the connection stays.
    pub fn discard(&self) {
        self.settle(Outcome::Discard);
    }

    /// Closes the channel and stops handing the connection out; it ends when
    /// its last lease does.
    pub fn retire(&self) {
        self.settle(Outcome::Retire);
    }

    fn settle(&self, outcome: Outcome) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut to_end = Vec::new();
        let close_channel = {
            let mut inner = self.core.lock();
            let reusable = {
                let mut state = locked(&self.entry.state);
                state.leases.retain(|(id, _)| *id != self.lease_id);
                *locked(&self.slot.cell.lease) = None;
                state.last_used = self.core.clock.now_ms();
                let reusable = outcome == Outcome::Keep
                    && !self.slot.cell.dead.load(Ordering::SeqCst)
                    && !state.dead
                    && is_current(&inner, &self.entry);
                if reusable {
                    state.idle.push(self.slot.clone());
                }
                reusable
            };
            let dead = locked(&self.entry.state).dead;
            if outcome == Outcome::Retire && !dead {
                PoolCore::retire(&mut inner, &self.entry, &mut to_end);
            } else {
                PoolCore::end_if_drained(&mut inner, &self.entry, &mut to_end);
            }
            !reusable
        };
        if close_channel {
            self.slot.cell.closing.store(true, Ordering::SeqCst);
            self.slot.cell.dead.store(true, Ordering::SeqCst);
            self.entry.link.close_channel(&self.slot.channel);
        }
        end_links(to_end);
    }
}

impl<L: Link> Drop for Lease<L> {
    /// A lease dropped without being settled (its job's future was cancelled)
    /// closes its channel, so the connection can still end.
    fn drop(&mut self) {
        self.settle(Outcome::Discard);
    }
}

/// A fingerprint of the settings that shape the SSH login: SHA-256 (hex) of
/// the JSON array `[host, port, username, password or "", key path or ""]`
/// (JS `JSON.stringify` form, port as a number, 22 when 0). It changes
/// whenever any of them changes, so an edited connection never keeps running
/// over a link opened with the old settings.
pub fn connection_signature(target: &SshTarget) -> String {
    let port = if target.port == 0 { 22 } else { target.port };
    let settings = json!([
        target.host,
        port,
        target.username,
        target.password.as_deref().unwrap_or(""),
        target.key_path.as_deref().unwrap_or(""),
    ]);
    format!("{:x}", Sha256::digest(settings.to_string().as_bytes()))
}

/// The pool; see the module docs for its rules.
pub struct ConnectionPool<Opener: LinkOpener> {
    opener: Opener,
    core: Arc<PoolCore<Opener::Link>>,
    idle_ms: i64,
}

type PoolLink<Opener> = <Opener as LinkOpener>::Link;

impl<Opener: LinkOpener> ConnectionPool<Opener> {
    pub fn new(opener: Opener, clock: Arc<dyn Clock>, idle_ms: i64) -> Arc<ConnectionPool<Opener>> {
        let core = PoolCore {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                retiring: Vec::new(),
                opening: HashMap::new(),
                generation: 0,
                next_id: 0,
            }),
            clock,
        };
        Arc::new(ConnectionPool { opener, core: Arc::new(core), idle_ms })
    }

    /// Hands out a channel on the connection for `key` (a configured
    /// connection's id), dialling `target` when there is no usable connection
    /// or `signature` differs from the one it was opened with (the old one is
    /// retired).
    pub async fn acquire(
        self: &Arc<Self>,
        key: &str,
        signature: &str,
        target: &SshTarget,
    ) -> Result<Lease<Opener::Link>, TransferError> {
        loop {
            let entry = match self.current_entry(key, signature) {
                Some(entry) => entry,
                None => self.connect(key, signature, target).await?,
            };
            // Counted before the channel opens, so a close_all or a settings
            // change in the meantime does not end the connection under this
            // lease.
            let Some((lease_id, sender)) = self.attach(&entry) else {
                // Ended between the hand-out and now: take another.
                continue;
            };
            return self.open_slot(entry, lease_id, sender).await;
        }
    }

    /// The usable connection of `key`; one opened with other settings is
    /// retired and none returned.
    fn current_entry(&self, key: &str, signature: &str) -> Option<Arc<Entry<PoolLink<Opener>>>> {
        let mut to_end = Vec::new();
        let found = {
            let mut inner = self.core.lock();
            match inner.entries.get(key).cloned() {
                Some(entry) if entry.signature != signature => {
                    PoolCore::retire(&mut inner, &entry, &mut to_end);
                    None
                }
                other => other,
            }
        };
        end_links(to_end);
        found
    }

    fn attach(&self, entry: &Arc<Entry<PoolLink<Opener>>>) -> Option<(u64, Arc<LostSender>)> {
        let mut inner = self.core.lock();
        let mut state = locked(&entry.state);
        if state.ended {
            return None;
        }
        inner.next_id += 1;
        let lease_id = inner.next_id;
        let sender = Arc::new(watch::channel(None).0);
        state.leases.push((lease_id, sender.clone()));
        Some((lease_id, sender))
    }

    async fn open_slot(
        &self,
        entry: Arc<Entry<PoolLink<Opener>>>,
        lease_id: u64,
        sender: Arc<LostSender>,
    ) -> Result<Lease<PoolLink<Opener>>, TransferError> {
        let reused = locked(&entry.state).idle.pop();
        let slot = match reused {
            Some(slot) => slot,
            None => {
                let cell = Arc::new(SlotCell::default());
                let on_lost: LostListener = {
                    let cell = cell.clone();
                    let weak_entry = Arc::downgrade(&entry);
                    Box::new(move |cause| {
                        if cell.closing.load(Ordering::SeqCst) {
                            return;
                        }
                        cell.dead.store(true, Ordering::SeqCst);
                        if let Some(entry) = weak_entry.upgrade() {
                            locked(&entry.state).idle.retain(|slot| !Arc::ptr_eq(&slot.cell, &cell));
                        }
                        let lease = locked(&cell.lease).clone();
                        if let Some(sender) = lease {
                            sender.send_replace(Some(TransferError::connection_lost(cause.as_deref())));
                        }
                    })
                };
                match entry.link.open_channel(on_lost).await {
                    Ok(channel) => Arc::new(Slot { channel, cell }),
                    Err(error) => {
                        let mut to_end = Vec::new();
                        {
                            let mut inner = self.core.lock();
                            locked(&entry.state).leases.retain(|(id, _)| *id != lease_id);
                            PoolCore::end_if_drained(&mut inner, &entry, &mut to_end);
                        }
                        end_links(to_end);
                        return Err(error);
                    }
                }
            }
        };
        *locked(&slot.cell.lease) = Some(sender.clone());
        // Closed between the handshake and now: the lease is lost already.
        if locked(&entry.state).dead || slot.cell.dead.load(Ordering::SeqCst) {
            sender.send_replace(Some(TransferError::connection_lost(None)));
        }
        Ok(Lease { core: self.core.clone(), entry, slot, lease_id, sender, ended: AtomicBool::new(false) })
    }

    /// The handshake for `key`, shared by every acquire that arrives while it
    /// runs.
    async fn connect(
        self: &Arc<Self>,
        key: &str,
        signature: &str,
        target: &SshTarget,
    ) -> HandshakeResult<PoolLink<Opener>> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut inner = self.core.lock();
            if let Some(opening) = inner.opening.get_mut(key).filter(|opening| opening.signature == signature) {
                opening.waiters.push(sender);
            } else {
                // Taken before opening: a close_all that lands while the
                // handshake is still running must still close this
                // connection when its leases end.
                let opened_in = inner.generation;
                inner.next_id += 1;
                let handshake_id = inner.next_id;
                inner.opening.insert(key.to_string(), Opening { signature: signature.to_string(), id: handshake_id, waiters: vec![sender] });
                // The handshake runs on its own task, so it finishes for
                // everyone waiting even when the job that started it is
                // cancelled.
                let pool = self.clone();
                let (key_owned, signature_owned, target_owned) = (key.to_string(), signature.to_string(), target.clone());
                tokio::spawn(async move {
                    let result = pool.handshake(&key_owned, &signature_owned, &target_owned, opened_in).await;
                    let waiters = {
                        let mut inner = pool.core.lock();
                        match inner.opening.get(&key_owned) {
                            Some(opening) if opening.id == handshake_id => inner.opening.remove(&key_owned).map(|opening| opening.waiters),
                            _ => None,
                        }
                    };
                    for waiter in waiters.unwrap_or_default() {
                        let _ = waiter.send(result.clone());
                    }
                });
            }
        }
        receiver.await.unwrap_or_else(|_| Err(TransferError::connection_lost(None)))
    }

    async fn handshake(
        &self,
        key: &str,
        signature: &str,
        target: &SshTarget,
        opened_in: u64,
    ) -> Result<Arc<Entry<PoolLink<Opener>>>, TransferError> {
        let link = self.opener.open(target, &LinkOptions::TRANSFERS).await?;
        let entry = Arc::new(Entry {
            key: key.to_string(),
            signature: signature.to_string(),
            link: link.clone(),
            shared: Arc::new(SharedState::default()),
            state: Mutex::new(EntryState { dead: false, ended: false, leases: Vec::new(), idle: Vec::new(), last_used: self.core.clock.now_ms() }),
        });
        let core: Weak<PoolCore<PoolLink<Opener>>> = Arc::downgrade(&self.core);
        let watched: Weak<Entry<PoolLink<Opener>>> = Arc::downgrade(&entry);
        // No lock is held: a link that is already closed calls this at once.
        link.on_closed(Box::new(move |cause| {
            if let (Some(core), Some(entry)) = (core.upgrade(), watched.upgrade()) {
                core.forget(&entry, cause);
            }
        }));

        let mut to_end = Vec::new();
        {
            let mut inner = self.core.lock();
            // A link that closed while it was being watched is never kept.
            if !locked(&entry.state).dead {
                if opened_in == inner.generation {
                    if let Some(previous) = inner.entries.get(key).cloned() {
                        PoolCore::retire(&mut inner, &previous, &mut to_end);
                    }
                    inner.entries.insert(key.to_string(), entry.clone());
                } else {
                    inner.retiring.push(entry.clone());
                }
            }
        }
        end_links(to_end);
        Ok(entry)
    }

    /// Ends every connection with no lease for the idle period; how many.
    pub fn close_idle(&self) -> usize {
        let now = self.core.clock.now_ms();
        let mut to_end = Vec::new();
        {
            let mut inner = self.core.lock();
            let candidates: Vec<_> = inner.entries.values().cloned().collect();
            for entry in candidates {
                let expired = {
                    let mut state = locked(&entry.state);
                    let expired = state.leases.is_empty() && !state.ended && now - state.last_used >= self.idle_ms;
                    if expired {
                        state.ended = true;
                        state.dead = true;
                    }
                    expired
                };
                if expired {
                    PoolCore::finish_end(&mut inner, &entry, &mut to_end);
                }
            }
        }
        let closed = to_end.len();
        end_links(to_end);
        closed
    }

    /// Ends idle connections now and busy ones when their last lease ends.
    pub fn close_all(&self) {
        let mut to_end = Vec::new();
        {
            let mut inner = self.core.lock();
            inner.generation += 1;
            let current: Vec<_> = inner.entries.values().cloned().collect();
            for entry in current {
                PoolCore::retire(&mut inner, &entry, &mut to_end);
            }
        }
        end_links(to_end);
    }

    /// Open connections: idle, busy or retiring.
    pub fn size(&self) -> usize {
        let inner = self.core.lock();
        inner.entries.len() + inner.retiring.len()
    }
}
