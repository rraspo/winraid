//! Scripted SSH links for the connection pool tests (the `fakeClient` /
//! `opener` helpers of `connection-pool.test.js`): each link counts how
//! often it was ended, hands out channels that carry the number of the link
//! they belong to, and can be closed, failed or have a channel ended from the
//! server side.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use winraid_lib::remote::ssh::SshTarget;
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::pool::{Link, LinkOpener, LinkOptions, LostListener};
use winraid_lib::transfer::sftp::{RemoteStat, SftpChannel};

/// A channel of a scripted link.
pub struct ScriptedChannel {
    /// The number of the link it belongs to (1 for the first one opened).
    pub link_id: usize,
    pub closed: AtomicUsize,
    on_lost: Mutex<Option<LostListener>>,
}

impl ScriptedChannel {
    /// The server ends this channel on its own.
    pub fn end_by_server(&self) {
        if let Some(listener) = self.on_lost.lock().unwrap().as_ref() {
            listener(None);
        }
    }

    pub fn closed_count(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }
}

impl SftpChannel for ScriptedChannel {
    async fn stat(&self, _path: &str) -> Result<RemoteStat, TransferError> {
        unreachable!("the pool tests never run an SFTP call")
    }

    async fn mkdir(&self, _path: &str) -> Result<(), TransferError> {
        unreachable!("the pool tests never run an SFTP call")
    }

    async fn upload(&self, _local: &Path, _remote: &str, _on_progress: &(dyn Fn(u64, u64) + Send + Sync)) -> Result<(), TransferError> {
        unreachable!("the pool tests never run an SFTP call")
    }

    async fn set_times(&self, _path: &str, _atime_seconds: u64, _mtime_seconds: u64) -> Result<(), TransferError> {
        unreachable!("the pool tests never run an SFTP call")
    }
}

/// One scripted connection.
pub struct ScriptedLink {
    pub id: usize,
    pub ended: AtomicUsize,
    closed: AtomicBool,
    listeners: Mutex<Vec<LostListener>>,
    channels: Mutex<Vec<Arc<ScriptedChannel>>>,
    channel_failure: Mutex<Option<TransferError>>,
    close_when_watched: bool,
}

impl ScriptedLink {
    pub fn ended_count(&self) -> usize {
        self.ended.load(Ordering::SeqCst)
    }

    pub fn channels(&self) -> Vec<Arc<ScriptedChannel>> {
        self.channels.lock().unwrap().clone()
    }

    /// The server closes the connection.
    pub fn close_by_server(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.fire(None);
    }

    /// The connection fails with `cause`.
    pub fn fail(&self, cause: &str) {
        self.closed.store(true, Ordering::SeqCst);
        self.fire(Some(cause.to_string()));
    }

    /// The next channel that is opened fails with `error`.
    pub fn fail_next_channel(&self, error: TransferError) {
        *self.channel_failure.lock().unwrap() = Some(error);
    }

    fn fire(&self, cause: Option<String>) {
        let listeners = std::mem::take(&mut *self.listeners.lock().unwrap());
        for listener in &listeners {
            listener(cause.clone());
        }
        // A pool that listens to a closed link forgets it; keep the
        // listeners for a later event of the other kind.
        self.listeners.lock().unwrap().extend(listeners);
    }
}

impl Link for ScriptedLink {
    type Channel = ScriptedChannel;

    fn on_closed(&self, listener: LostListener) {
        self.listeners.lock().unwrap().push(listener);
        if self.close_when_watched {
            self.closed.store(true, Ordering::SeqCst);
            self.fire(None);
        }
    }

    async fn open_channel(&self, on_lost: LostListener) -> Result<Arc<ScriptedChannel>, TransferError> {
        if let Some(error) = self.channel_failure.lock().unwrap().take() {
            return Err(error);
        }
        let channel = Arc::new(ScriptedChannel { link_id: self.id, closed: AtomicUsize::new(0), on_lost: Mutex::new(Some(on_lost)) });
        self.channels.lock().unwrap().push(channel.clone());
        Ok(channel)
    }

    fn close_channel(&self, channel: &ScriptedChannel) {
        channel.closed.fetch_add(1, Ordering::SeqCst);
    }

    fn end(&self) {
        self.ended.fetch_add(1, Ordering::SeqCst);
        self.closed.store(true, Ordering::SeqCst);
        self.fire(None);
    }
}

/// Opens scripted links, numbering them from 1.
#[derive(Default)]
pub struct ScriptedOpener {
    links: Mutex<Vec<Arc<ScriptedLink>>>,
    failure: Mutex<Option<TransferError>>,
    opens: AtomicUsize,
    close_when_watched: AtomicBool,
    delay_ms: AtomicUsize,
}

impl ScriptedOpener {
    pub fn new() -> Arc<ScriptedOpener> {
        Arc::new(ScriptedOpener::default())
    }

    /// Every open fails with `error` from now on.
    pub fn fail_with(&self, error: TransferError) {
        *self.failure.lock().unwrap() = Some(error);
    }

    pub fn stop_failing(&self) {
        *self.failure.lock().unwrap() = None;
    }

    /// Links opened from now on report themselves closed as soon as the pool
    /// starts watching them (before any lease is handed out).
    pub fn close_links_when_watched(&self) {
        self.close_when_watched.store(true, Ordering::SeqCst);
    }

    /// Every open waits this many real milliseconds (so acquires overlap).
    pub fn slow_handshake(&self, milliseconds: usize) {
        self.delay_ms.store(milliseconds, Ordering::SeqCst);
    }

    /// How many opens were attempted.
    pub fn open_count(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }

    pub fn links(&self) -> Vec<Arc<ScriptedLink>> {
        self.links.lock().unwrap().clone()
    }

    pub fn link(&self, number: usize) -> Arc<ScriptedLink> {
        self.links.lock().unwrap()[number - 1].clone()
    }
}

/// The pool takes its opener by value; this hands it a shared one.
pub struct SharedOpener(pub Arc<ScriptedOpener>);

impl LinkOpener for SharedOpener {
    type Link = ScriptedLink;

    async fn open(&self, _target: &SshTarget, _options: &LinkOptions) -> Result<Arc<ScriptedLink>, TransferError> {
        self.0.opens.fetch_add(1, Ordering::SeqCst);
        let delay = self.0.delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay as u64)).await;
        }
        if let Some(error) = self.0.failure.lock().unwrap().clone() {
            return Err(error);
        }
        let id = self.0.links.lock().unwrap().len() + 1;
        let link = Arc::new(ScriptedLink {
            id,
            ended: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            listeners: Mutex::new(Vec::new()),
            channels: Mutex::new(Vec::new()),
            channel_failure: Mutex::new(None),
            close_when_watched: self.0.close_when_watched.load(Ordering::SeqCst),
        });
        self.0.links.lock().unwrap().push(link.clone());
        Ok(link)
    }
}

/// A login target for the pool tests.
pub fn target(host: &str) -> SshTarget {
    SshTarget { host: host.to_string(), port: 22, username: "user".to_string(), password: Some("secret".to_string()), key_path: None }
}
