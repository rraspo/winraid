//! An in-memory NAS behind the SFTP backend: the Rust twin of the fake NAS in
//! `electron/transfer/contract-harness.js`. Opening a connection is
//! [`FakeOpener::open`], a channel is a [`FakeChannel`]; both record what the
//! engine did so a scenario can assert on it, and any of it can be made to
//! fail.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use winraid_lib::remote::ssh::SshTarget;
use winraid_lib::transfer::errors::TransferError;
use winraid_lib::transfer::pool::{Link, LinkOpener, LinkOptions, LostListener};
use winraid_lib::transfer::sftp::{RemoteStat, SftpChannel};

use super::{drive_with_progress, BoxFuture, ManualClock, ProgressSink};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Dir,
    File { size: u64, mtime: u64, atime: u64 },
}

/// What the NAS holds for a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub size: u64,
    pub mtime: u64,
    pub atime: u64,
}

/// One connection attempt.
#[derive(Clone, Debug)]
pub struct Connect {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub options: LinkOptions,
    /// Manual-clock milliseconds.
    pub at: i64,
}

/// One upload started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutCall {
    pub local: String,
    pub remote: String,
    pub size: u64,
}

/// One setstat accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetStat {
    pub path: String,
    pub atime: u64,
    pub mtime: u64,
}

pub type ConnectError = Arc<dyn Fn(&SshTarget) -> Option<TransferError> + Send + Sync>;
type PutBehaviour = Box<dyn FnOnce(PutCtx) -> BoxFuture<Result<(), TransferError>> + Send>;

#[derive(Default)]
struct Inner {
    entries: BTreeMap<String, Entry>,
    connects: Vec<Connect>,
    connect_ends: usize,
    open_links: Vec<Arc<FakeLink>>,
    mkdir_calls: Vec<String>,
    mkdir_error: Option<TransferError>,
    channels: Vec<Arc<FakeChannel>>,
    stat_calls: Vec<String>,
    put_calls: Vec<PutCall>,
    setstat_calls: Vec<SetStat>,
    setstat_error: bool,
    put_script: VecDeque<(Option<String>, PutBehaviour)>,
    connect_error: Option<ConnectError>,
    channels_opened: usize,
}

pub struct FakeNas {
    inner: Mutex<Inner>,
    clock: Arc<ManualClock>,
}

/// Lets a scenario release an upload it asked to hold.
pub struct Hold {
    gate: Arc<Notify>,
}

impl Hold {
    /// The held upload completes (at once if it has not reached the gate yet).
    pub fn release(&self) {
        self.gate.notify_one();
    }
}

/// What an upload behaviour works with.
pub struct PutCtx {
    pub local: String,
    pub remote: String,
    pub size: u64,
    nas: Arc<FakeNas>,
    progress: ProgressSink,
}

impl PutCtx {
    /// Reports `bytes` sent.
    pub fn step(&self, bytes: u64) {
        self.progress.emit(bytes, self.size);
    }

    /// Leaves `bytes` of the file on the remote.
    pub fn write_partial(&self, bytes: u64) {
        self.nas.inner.lock().unwrap().entries.insert(self.remote.clone(), Entry::File { size: bytes, mtime: 0, atime: 0 });
    }

    /// Finishes: half, the whole file written, 100%.
    pub fn complete(&self) {
        self.step(self.size / 2);
        self.nas.inner.lock().unwrap().entries.insert(self.remote.clone(), Entry::File { size: self.size, mtime: 0, atime: 0 });
        self.step(self.size);
    }
}

impl FakeNas {
    pub fn new(clock: Arc<ManualClock>) -> Arc<FakeNas> {
        Arc::new(FakeNas { inner: Mutex::new(Inner::default()), clock })
    }

    // --- seeding and reading -------------------------------------------

    pub fn seed_file(&self, path: &str, size: u64) {
        self.inner.lock().unwrap().entries.insert(path.to_string(), Entry::File { size, mtime: 0, atime: 0 });
    }

    pub fn seed_dir(&self, path: &str) {
        self.inner.lock().unwrap().entries.insert(path.to_string(), Entry::Dir);
    }

    pub fn file(&self, path: &str) -> Option<RemoteFile> {
        match self.inner.lock().unwrap().entries.get(path) {
            Some(Entry::File { size, mtime, atime }) => Some(RemoteFile { size: *size, mtime: *mtime, atime: *atime }),
            _ => None,
        }
    }

    pub fn has(&self, path: &str) -> bool {
        self.inner.lock().unwrap().entries.contains_key(path)
    }

    pub fn connects(&self) -> Vec<Connect> {
        self.inner.lock().unwrap().connects.clone()
    }

    pub fn connect_count(&self) -> usize {
        self.inner.lock().unwrap().connects.len()
    }

    pub fn connects_to(&self, host: &str) -> usize {
        self.inner.lock().unwrap().connects.iter().filter(|connect| connect.host == host).count()
    }

    /// How many times a connection was ended by the engine.
    pub fn connect_ends(&self) -> usize {
        self.inner.lock().unwrap().connect_ends
    }

    /// Connections currently open (not ended, not dropped).
    pub fn open_links(&self) -> usize {
        self.inner.lock().unwrap().open_links.len()
    }

    pub fn channels_opened(&self) -> usize {
        self.inner.lock().unwrap().channels_opened
    }

    pub fn mkdir_calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().mkdir_calls.clone()
    }

    pub fn put_calls(&self) -> Vec<PutCall> {
        self.inner.lock().unwrap().put_calls.clone()
    }

    /// Every path the backend asked about, in order.
    pub fn stat_paths(&self) -> Vec<String> {
        self.inner.lock().unwrap().stat_calls.clone()
    }

    pub fn put_remotes(&self) -> Vec<String> {
        self.put_calls().into_iter().map(|call| call.remote).collect()
    }

    pub fn setstat_calls(&self) -> Vec<SetStat> {
        self.inner.lock().unwrap().setstat_calls.clone()
    }

    // --- failure injection ---------------------------------------------

    /// Setting stats fails from now on (`Failure`).
    pub fn set_setstat_error(&self, failing: bool) {
        self.inner.lock().unwrap().setstat_error = failing;
    }

    /// The next upload blocks (after reporting half) until released.
    pub fn hold_next(&self) -> Hold {
        self.hold(None)
    }

    /// The next upload to `remote` blocks (after reporting half) until
    /// released, whichever order the uploads start in.
    pub fn hold_for(&self, remote: &str) -> Hold {
        self.hold(Some(remote.to_string()))
    }

    fn hold(&self, remote: Option<String>) -> Hold {
        let gate = Arc::new(Notify::new());
        let waiting = gate.clone();
        self.script(remote, move |ctx| async move {
            ctx.step(ctx.size / 2);
            waiting.notified().await;
            ctx.complete();
            Ok(())
        });
        Hold { gate }
    }

    /// The next upload writes `bytes` then fails with `error`.
    pub fn fail_next(&self, error: TransferError, bytes: u64) {
        self.script_next(move |ctx| async move {
            if bytes > 0 {
                ctx.write_partial(bytes);
                ctx.step(bytes);
            }
            Err(error)
        });
    }

    /// The next upload runs `behaviour`.
    pub fn script_next<Behaviour, Fut>(&self, behaviour: Behaviour)
    where
        Behaviour: FnOnce(PutCtx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), TransferError>> + Send + 'static,
    {
        self.script(None, behaviour);
    }

    fn script<Behaviour, Fut>(&self, remote: Option<String>, behaviour: Behaviour)
    where
        Behaviour: FnOnce(PutCtx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), TransferError>> + Send + 'static,
    {
        let boxed: PutBehaviour = Box::new(move |ctx| Box::pin(behaviour(ctx)));
        self.inner.lock().unwrap().put_script.push_back((remote, boxed));
    }

    /// The NAS drops every open connection (sshd restarted, cable pulled).
    pub fn drop_all(&self) {
        let links: Vec<Arc<FakeLink>> = self.inner.lock().unwrap().open_links.clone();
        for link in links {
            link.drop_by_server();
        }
    }

    /// Every open connection fails with `cause` (a transport error such as a
    /// reset), as the client reports it.
    pub fn fail_open_links(&self, cause: &str) {
        let links: Vec<Arc<FakeLink>> = self.inner.lock().unwrap().open_links.clone();
        for link in links {
            link.fail_by_server(cause);
        }
    }

    /// Every SFTP channel ends on its own while its connection stays up.
    pub fn end_channels_by_server(&self) {
        let channels: Vec<Arc<FakeChannel>> = self.inner.lock().unwrap().channels.clone();
        for channel in channels {
            if let Some(listener) = channel.on_lost.lock().unwrap().as_ref() {
                listener(None);
            }
        }
    }

    /// Removes a file or folder entry (it vanished on the NAS).
    pub fn remove(&self, path: &str) {
        self.inner.lock().unwrap().entries.remove(path);
    }

    /// Every `mkdir` answers with `error` (and creates nothing) while set.
    pub fn script_mkdir_error(&self, error: Option<TransferError>) {
        self.inner.lock().unwrap().mkdir_error = error;
    }

    /// A NAS that stops accepting connections does not keep serving the links
    /// it already had: setting an error drops them. `error` is asked for each
    /// attempt; `None` lets it through.
    pub fn set_connect_error(&self, error: Option<ConnectError>) {
        let failing = error.is_some();
        self.inner.lock().unwrap().connect_error = error;
        if failing {
            self.drop_all();
        }
    }

    /// Every connection attempt fails with `error`.
    pub fn fail_connections(&self, error: TransferError) {
        self.set_connect_error(Some(Arc::new(move |_target| Some(error.clone()))));
    }

    /// Only attempts to `host` fail.
    pub fn fail_host(&self, host: &str, error: TransferError) {
        let host = host.to_string();
        self.set_connect_error(Some(Arc::new(move |target| (target.host == host).then(|| error.clone()))));
    }

    pub fn allow_connections(&self) {
        self.set_connect_error(None);
    }

    fn remove_link(&self, link: &Arc<FakeLink>) {
        self.inner.lock().unwrap().open_links.retain(|open| !Arc::ptr_eq(open, link));
    }
}

/// Dials the fake NAS.
pub struct FakeOpener {
    pub nas: Arc<FakeNas>,
}

impl LinkOpener for FakeOpener {
    type Link = FakeLink;

    async fn open(&self, target: &SshTarget, options: &LinkOptions) -> Result<Arc<FakeLink>, TransferError> {
        let failure = {
            let mut inner = self.nas.inner.lock().unwrap();
            inner.connects.push(Connect {
                host: target.host.clone(),
                port: target.port,
                username: target.username.clone(),
                options: *options,
                at: self.nas.clock.now(),
            });
            inner.connect_error.clone()
        };
        if let Some(failure) = failure.and_then(|ask| ask(target)) {
            return Err(failure);
        }
        let nas = self.nas.clone();
        let link = Arc::new_cyclic(|weak| FakeLink {
            nas,
            open: AtomicBool::new(true),
            listeners: Mutex::new(Vec::new()),
            weak: weak.clone(),
        });
        self.nas.inner.lock().unwrap().open_links.push(link.clone());
        Ok(link)
    }
}

/// An SSH connection to the fake NAS.
pub struct FakeLink {
    nas: Arc<FakeNas>,
    open: AtomicBool,
    listeners: Mutex<Vec<LostListener>>,
    weak: std::sync::Weak<FakeLink>,
}

impl FakeLink {
    fn me(&self) -> Arc<FakeLink> {
        self.weak.upgrade().expect("link alive")
    }

    fn fire_closed(&self) {
        let listeners = std::mem::take(&mut *self.listeners.lock().unwrap());
        for listener in &listeners {
            listener(None);
        }
    }

    /// The connection errors with `cause`.
    pub fn fail_by_server(&self, cause: &str) {
        if !self.open.swap(false, Ordering::SeqCst) {
            return;
        }
        self.nas.remove_link(&self.me());
        let listeners = std::mem::take(&mut *self.listeners.lock().unwrap());
        for listener in &listeners {
            listener(Some(cause.to_string()));
        }
    }

    /// The server closes the connection.
    pub fn drop_by_server(&self) {
        if !self.open.swap(false, Ordering::SeqCst) {
            return;
        }
        self.nas.remove_link(&self.me());
        self.fire_closed();
    }
}

impl Link for FakeLink {
    type Channel = FakeChannel;

    fn on_closed(&self, listener: LostListener) {
        self.listeners.lock().unwrap().push(listener);
    }

    async fn open_channel(&self, on_lost: LostListener) -> Result<Arc<FakeChannel>, TransferError> {
        if !self.open.load(Ordering::SeqCst) {
            return Err(TransferError::message("Not connected"));
        }
        let channel = Arc::new(FakeChannel { nas: self.nas.clone(), on_lost: Mutex::new(Some(on_lost)) });
        let mut inner = self.nas.inner.lock().unwrap();
        inner.channels_opened += 1;
        inner.channels.push(channel.clone());
        Ok(channel)
    }

    fn close_channel(&self, _channel: &FakeChannel) {}

    fn end(&self) {
        self.nas.inner.lock().unwrap().connect_ends += 1;
        if !self.open.swap(false, Ordering::SeqCst) {
            return;
        }
        self.nas.remove_link(&self.me());
        self.fire_closed();
    }
}

/// An SFTP channel on the fake NAS.
pub struct FakeChannel {
    nas: Arc<FakeNas>,
    on_lost: Mutex<Option<LostListener>>,
}

impl SftpChannel for FakeChannel {
    async fn stat(&self, path: &str) -> Result<RemoteStat, TransferError> {
        let mut inner = self.nas.inner.lock().unwrap();
        inner.stat_calls.push(path.to_string());
        match inner.entries.get(path) {
            None => Err(TransferError::sftp(2, "No such file")),
            Some(Entry::Dir) => Ok(RemoteStat { size: 0, is_dir: true }),
            Some(Entry::File { size, .. }) => Ok(RemoteStat { size: *size, is_dir: false }),
        }
    }

    async fn mkdir(&self, path: &str) -> Result<(), TransferError> {
        let mut inner = self.nas.inner.lock().unwrap();
        inner.mkdir_calls.push(path.to_string());
        if let Some(error) = inner.mkdir_error.clone() {
            // Statuses 4 and 11 are how servers say "it is already there".
            if matches!(error.status, Some(4 | 11)) {
                inner.entries.insert(path.to_string(), Entry::Dir);
            }
            return Err(error);
        }
        if inner.entries.contains_key(path) {
            return Err(TransferError::sftp(4, "Failure"));
        }
        inner.entries.insert(path.to_string(), Entry::Dir);
        Ok(())
    }

    async fn upload(
        &self,
        local: &Path,
        remote: &str,
        on_progress: &(dyn Fn(u64, u64) + Send + Sync),
    ) -> Result<(), TransferError> {
        let local_text = local.to_string_lossy().into_owned();
        let size = match std::fs::metadata(local) {
            Ok(metadata) => metadata.len(),
            Err(_) => {
                return Err(TransferError::local(
                    "ENOENT",
                    &local_text,
                    format!("ENOENT: no such file or directory, stat '{local_text}'"),
                ))
            }
        };
        let behaviour = {
            let mut inner = self.nas.inner.lock().unwrap();
            inner.put_calls.push(PutCall { local: local_text.clone(), remote: remote.to_string(), size });
            // A server refuses to write into a folder that is not there.
            let parent = remote.rsplit_once('/').map(|(folder, _)| folder).unwrap_or("");
            if !parent.is_empty() && !matches!(inner.entries.get(parent), Some(Entry::Dir)) {
                return Err(TransferError::sftp(2, "No such file"));
            }
            let position = inner
                .put_script
                .iter()
                .position(|(only_for, _)| only_for.as_deref().is_none_or(|wanted| wanted == remote));
            position.and_then(|index| inner.put_script.remove(index)).map(|(_, behaviour)| behaviour)
        };
        let nas = self.nas.clone();
        let remote_path = remote.to_string();
        drive_with_progress(on_progress, move |progress| {
            let ctx = PutCtx { local: local_text, remote: remote_path, size, nas, progress };
            let run: BoxFuture<Result<(), TransferError>> = match behaviour {
                Some(behaviour) => behaviour(ctx),
                None => Box::pin(async move {
                    ctx.complete();
                    Ok(())
                }),
            };
            run
        })
        .await
    }

    async fn set_times(&self, path: &str, atime_seconds: u64, mtime_seconds: u64) -> Result<(), TransferError> {
        let mut inner = self.nas.inner.lock().unwrap();
        if inner.setstat_error {
            return Err(TransferError::message("Failure"));
        }
        inner.setstat_calls.push(SetStat { path: path.to_string(), atime: atime_seconds, mtime: mtime_seconds });
        if let Some(Entry::File { mtime, atime, .. }) = inner.entries.get_mut(path) {
            *mtime = mtime_seconds;
            *atime = atime_seconds;
        }
        Ok(())
    }
}
