//! The watcher running in the app: a background thread that owns the
//! [`Hub`], sleeps until the hub's next deadline or until a source has new
//! events (never polling the hub while idle), and turns what the hub reports
//! into log lines, `watcher:status` payloads and detected files.
//!
//! Log wording follows `electron/watcher.js` and `electron/main.js`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::desktop::logger::LogLevel;

use super::hub::{states_to_json, AlreadyTransferred, Hub, HubDeps, HubOutput, WatchError, WatcherHub};
use super::live::{FsLister, FsSizeProbe, NotifySource, SourceQueue, SystemClock};
use super::rules::{is_extension_blocked, ExtensionFilter};
use super::stability::{Clock, ELECTRON_POLICY};

/// Most directory entries the initial scan reads per watcher between two
/// looks at the command channel.
const SCAN_BATCH: usize = 2000;

/// How often a running watcher's folder is checked for still being there. A
/// folder renamed away (Explorer's delete moves it to the Recycle Bin) or on
/// an unplugged drive does not always produce an event for the folder
/// itself.
const ROOT_CHECK_INTERVAL: Duration = Duration::from_secs(3);

pub type LogFn = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;
/// Pushes one `watcher:status` payload to the renderer.
pub type StatusFn = Arc<dyn Fn(Value) + Send + Sync>;
/// The connection record with an id, read fresh from the config.
pub type ConnectionFn = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

/// A stable file that passed the connection's extension filters, ready to be
/// queued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReady {
    pub connection_id: String,
    pub path: PathBuf,
    /// The remote path relative to the connection's root, `/`-separated: the
    /// base name in `flat` mode, else the path under the watch folder.
    pub rel_path: String,
    /// Found by the initial scan rather than by a live event.
    pub initial: bool,
}

/// Where detected files go.
pub trait FileReadySink: Send {
    fn file_ready(&mut self, file: FileReady);
}

/// Logs detected files instead of queueing them: what the service's own
/// tests use in place of the transfer engine's sink.
#[cfg(test)]
pub struct PendingEngineSink {
    log: LogFn,
}

#[cfg(test)]
impl PendingEngineSink {
    pub fn new(log: LogFn) -> PendingEngineSink {
        PendingEngineSink { log }
    }
}

#[cfg(test)]
impl FileReadySink for PendingEngineSink {
    fn file_ready(&mut self, file: FileReady) {
        (self.log)(LogLevel::Info, &format!("Queued (pending engine): {}", file.rel_path));
    }
}

/// Everything the service needs from the app.
pub struct ServiceDeps {
    pub log: LogFn,
    pub emit_status: StatusFn,
    pub connection: ConnectionFn,
    pub sink: Box<dyn FileReadySink>,
    /// Whether the transfer queue already knows a file of the initial scan.
    pub already_transferred: AlreadyTransferred,
}

/// The remote relative path for a detected file, as `main.js` computes it.
pub fn rel_path(connection: &Value, watch_folder: &Path, path: &Path) -> String {
    if connection.get("folderMode").and_then(Value::as_str) == Some("flat") {
        return path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let base = connection.get("localFolder").and_then(Value::as_str).map(Path::new).unwrap_or(watch_folder);
    let relative = path.strip_prefix(base).or_else(|_| path.strip_prefix(watch_folder)).unwrap_or(path);
    relative.to_string_lossy().replace('\\', "/")
}

/// Turns hub outputs into log lines, status pushes and detected files.
pub struct Reporter {
    log: LogFn,
    emit_status: StatusFn,
    connection: ConnectionFn,
    sink: Box<dyn FileReadySink>,
}

impl Reporter {
    pub fn new(deps: ServiceDeps) -> Reporter {
        Reporter { log: deps.log, emit_status: deps.emit_status, connection: deps.connection, sink: deps.sink }
    }

    fn info(&self, message: &str) {
        (self.log)(LogLevel::Info, message);
    }

    fn warn(&self, message: &str) {
        (self.log)(LogLevel::Warn, message);
    }

    fn error(&self, message: &str) {
        (self.log)(LogLevel::Error, message);
    }

    /// Handles one output; `folders` holds each watcher's folder and `status`
    /// builds the current `watcher:status` payload.
    pub fn report(&mut self, output: HubOutput, folders: &BTreeMap<String, PathBuf>, status: &dyn Fn() -> Value) {
        match output {
            HubOutput::Ready { connection_id, path, initial } => {
                self.info(&format!("File ready [{connection_id}]: {}", path.display()));
                let Some(connection) = (self.connection)(&connection_id) else {
                    self.warn(&format!("File detected for unknown connection {connection_id} — skipping"));
                    return;
                };
                if is_extension_blocked(&path, &ExtensionFilter::from_connection(&connection)) {
                    self.info(&format!("Skipping (extension filtered) [{connection_id}]: {}", path.display()));
                    return;
                }
                let watch_folder = folders.get(&connection_id).cloned().unwrap_or_default();
                let rel_path = rel_path(&connection, &watch_folder, &path);
                self.sink.file_ready(FileReady { connection_id, path, rel_path, initial });
            }
            HubOutput::Gone { path, .. } => self.warn(&format!("File gone before transfer: {}", path.display())),
            HubOutput::Unreadable { connection_id, path, kind } => self.warn(&format!(
                "File stayed locked and was skipped [{connection_id}]: {} ({kind})",
                path.display()
            )),
            HubOutput::Deleted { connection_id, path } => {
                self.info(&format!("File deleted [{connection_id}]: {}", path.display()))
            }
            HubOutput::DirCreated { connection_id, path } => {
                self.info(&format!("Directory created [{connection_id}]: {}", path.display()))
            }
            HubOutput::DirDeleted { connection_id, path } => {
                self.info(&format!("Directory deleted [{connection_id}]: {}", path.display()))
            }
            HubOutput::SourceError { connection_id, message } => {
                self.error(&format!("Watcher [{connection_id}] error: {message}"))
            }
            HubOutput::ScanWarning { connection_id, dir, kind } => {
                self.warn(&format!("Watcher [{connection_id}] cannot read dir {}: {kind}", dir.display()))
            }
            HubOutput::FolderLost { connection_id, error } => {
                self.error(&format!("Watcher [{connection_id}] stopped: {error}"))
            }
            HubOutput::StatusChanged => (self.emit_status)(status()),
        }
    }
}

enum Command {
    Start { id: String, folder: PathBuf, reply: SyncSender<Result<(), WatchError>> },
    Stop { id: String, reply: SyncSender<()> },
    StopAll { reply: SyncSender<()> },
    States { reply: SyncSender<Value> },
    Wake,
    Shutdown { reply: SyncSender<()> },
}

/// The handle commands use to reach the watcher thread. Every call waits for
/// the thread to apply it, so a `list` right after a `start` sees the new
/// watcher.
pub struct WatchService {
    commands: Sender<Command>,
}

impl WatchService {
    /// Starts the watcher thread. A file of the initial scan that the
    /// queue already knows (`already_transferred`) is not reported again.
    pub fn spawn(deps: ServiceDeps) -> WatchService {
        let already_transferred = deps.already_transferred.clone();
        let (commands, inbox) = mpsc::channel();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
        let hub = Hub::new(HubDeps {
            clock: clock.clone(),
            probe: Arc::new(FsSizeProbe),
            lister: Arc::new(FsLister),
            already_transferred,
            policy: ELECTRON_POLICY,
            scan_batch: SCAN_BATCH,
        });
        let driver = Driver {
            hub,
            clock,
            reporter: Reporter::new(deps),
            inbox,
            commands: commands.clone(),
            wake_pending: Arc::new(AtomicBool::new(false)),
            sources: BTreeMap::new(),
            last_root_check: Duration::ZERO,
        };
        thread::Builder::new()
            .name("winraid-watcher".to_string())
            .spawn(move || driver.run())
            .expect("the watcher thread starts");
        WatchService { commands }
    }

    fn ask<T>(&self, command: impl FnOnce(SyncSender<T>) -> Command) -> Option<T> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.commands.send(command(reply)).ok()?;
        answer.recv().ok()
    }

    /// Starts (or restarts) a connection's watcher on `folder`.
    pub fn start(&self, id: &str, folder: &Path) -> Result<(), WatchError> {
        let folder_buf = folder.to_path_buf();
        self.ask(|reply| Command::Start { id: id.to_string(), folder: folder_buf, reply })
            .unwrap_or_else(|| Err(WatchError::FolderUnreadable { folder: folder.to_path_buf(), kind: std::io::ErrorKind::Other }))
    }

    pub fn stop(&self, id: &str) {
        self.ask(|reply| Command::Stop { id: id.to_string(), reply });
    }

    pub fn stop_all(&self) {
        self.ask(|reply| Command::StopAll { reply });
    }

    /// The `watcher:list` / `watcher:status` payload.
    pub fn states_json(&self) -> Value {
        self.ask(|reply| Command::States { reply }).unwrap_or_else(|| Value::Object(Default::default()))
    }

    /// Stops every watcher and ends the thread.
    pub fn shutdown(&self) {
        self.ask(|reply| Command::Shutdown { reply });
    }
}

struct Driver {
    hub: Hub,
    clock: Arc<dyn Clock>,
    reporter: Reporter,
    inbox: Receiver<Command>,
    commands: Sender<Command>,
    wake_pending: Arc<AtomicBool>,
    /// Each watcher's folder and the queue its notify source fills.
    sources: BTreeMap<String, (PathBuf, Arc<SourceQueue>)>,
    last_root_check: Duration,
}

impl Driver {
    fn run(mut self) {
        loop {
            let first = match self.next_wake() {
                None => match self.inbox.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                },
                Some(wait) if wait.is_zero() => match self.inbox.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                },
                Some(wait) => match self.inbox.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            let mut pending = first.into_iter().collect::<Vec<_>>();
            while let Ok(command) = self.inbox.try_recv() {
                pending.push(command);
            }
            for command in pending {
                if !self.apply(command) {
                    return;
                }
            }
            self.check_roots();
            let outputs = self.hub.tick();
            self.report(outputs);
        }
    }

    /// How long to sleep: until the hub's next deadline, or the next folder
    /// check while anything is watched; `None` sleeps until a command or a
    /// source wakes the thread.
    fn next_wake(&self) -> Option<Duration> {
        let now = self.clock.now();
        let root_check = self
            .sources
            .keys()
            .any(|id| self.hub.is_watching(id))
            .then(|| self.last_root_check + ROOT_CHECK_INTERVAL);
        let due = match (self.hub.next_deadline(), root_check) {
            (Some(hub), Some(check)) => Some(hub.min(check)),
            (hub, check) => hub.or(check),
        };
        due.map(|at| at.saturating_sub(now))
    }

    fn check_roots(&mut self) {
        let now = self.clock.now();
        if now < self.last_root_check + ROOT_CHECK_INTERVAL {
            return;
        }
        self.last_root_check = now;
        for (id, (folder, queue)) in &self.sources {
            if self.hub.is_watching(id) && !folder.is_dir() {
                queue.push(vec![super::hub::FsEvent::RootRemoved]);
            }
        }
    }

    fn report(&mut self, outputs: Vec<HubOutput>) {
        if outputs.is_empty() {
            return;
        }
        let folders: BTreeMap<String, PathBuf> =
            self.sources.iter().map(|(id, (folder, _))| (id.clone(), folder.clone())).collect();
        let hub = &self.hub;
        let status = || states_to_json(&hub.states());
        for output in outputs {
            self.reporter.report(output, &folders, &status);
        }
    }

    fn emit_status(&self) {
        (self.reporter.emit_status)(states_to_json(&self.hub.states()));
    }

    /// Applies one command; `false` ends the thread.
    fn apply(&mut self, command: Command) -> bool {
        match command {
            Command::Wake => self.wake_pending.store(false, Ordering::SeqCst),
            Command::Start { id, folder, reply } => {
                let result = self.start(&id, &folder);
                self.emit_status();
                let _ = reply.send(result);
            }
            Command::Stop { id, reply } => {
                if self.sources.remove(&id).is_some() || self.hub.states().contains_key(&id) {
                    self.hub.stop(&id);
                    self.reporter.info(&format!("Watcher [{id}] stopped."));
                }
                self.emit_status();
                let _ = reply.send(());
            }
            Command::StopAll { reply } => {
                self.stop_all();
                self.emit_status();
                let _ = reply.send(());
            }
            Command::States { reply } => {
                let _ = reply.send(states_to_json(&self.hub.states()));
            }
            Command::Shutdown { reply } => {
                self.stop_all();
                let _ = reply.send(());
                return false;
            }
        }
        true
    }

    fn start(&mut self, id: &str, folder: &Path) -> Result<(), WatchError> {
        let wake_pending = self.wake_pending.clone();
        let commands = self.commands.clone();
        let queue = SourceQueue::new(Box::new(move || {
            if !wake_pending.swap(true, Ordering::SeqCst) {
                let _ = commands.send(Command::Wake);
            }
        }));
        let result = self.hub.start(id, folder, Box::new(NotifySource::new(queue.clone())));
        self.sources.insert(id.to_string(), (folder.to_path_buf(), queue));
        match &result {
            Ok(()) => self.reporter.info(&format!("Watcher [{id}] watching: {}", folder.display())),
            Err(error) => self.reporter.error(&format!("Watcher [{id}] not started: {error}")),
        }
        result
    }

    fn stop_all(&mut self) {
        let ids: Vec<String> = self.hub.states().into_keys().collect();
        self.hub.stop_all();
        self.sources.clear();
        for id in ids {
            self.reporter.info(&format!("Watcher [{id}] stopped."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    type Lines = Arc<Mutex<Vec<(LogLevel, String)>>>;

    struct CollectingSink(Arc<Mutex<Vec<FileReady>>>);

    impl FileReadySink for CollectingSink {
        fn file_ready(&mut self, file: FileReady) {
            self.0.lock().unwrap().push(file);
        }
    }

    type Files = Arc<Mutex<Vec<FileReady>>>;
    type Statuses = Arc<Mutex<Vec<Value>>>;

    fn reporter(connection: Option<Value>) -> (Reporter, Lines, Files, Statuses) {
        let lines: Lines = Arc::default();
        let files: Arc<Mutex<Vec<FileReady>>> = Arc::default();
        let statuses: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log_lines = lines.clone();
        let pushed = statuses.clone();
        let reporter = Reporter::new(ServiceDeps {
            log: Arc::new(move |level, message| log_lines.lock().unwrap().push((level, message.to_string()))),
            emit_status: Arc::new(move |payload| pushed.lock().unwrap().push(payload)),
            connection: Arc::new(move |_id| connection.clone()),
            sink: Box::new(CollectingSink(files.clone())),
            already_transferred: Arc::new(|_, _| false),
        });
        (reporter, lines, files, statuses)
    }

    fn folder() -> PathBuf {
        std::env::temp_dir().join("Videos")
    }

    fn folders() -> BTreeMap<String, PathBuf> {
        BTreeMap::from([("c1".to_string(), folder())])
    }

    fn ready(path: PathBuf, initial: bool) -> HubOutput {
        HubOutput::Ready { connection_id: "c1".to_string(), path, initial }
    }

    #[test]
    fn a_ready_file_is_logged_and_handed_on_with_its_relative_path() {
        let connection = json!({ "id": "c1", "localFolder": folder().to_string_lossy(), "folderMode": "mirror" });
        let (mut reporter, lines, files, _) = reporter(Some(connection));
        let path = folder().join("Season 1").join("e01.mkv");
        reporter.report(ready(path.clone(), true), &folders(), &|| json!({}));

        assert_eq!(lines.lock().unwrap()[0], (LogLevel::Info, format!("File ready [c1]: {}", path.display())));
        assert_eq!(
            files.lock().unwrap().as_slice(),
            [FileReady { connection_id: "c1".to_string(), path, rel_path: "Season 1/e01.mkv".to_string(), initial: true }]
        );
    }

    #[test]
    fn flat_mode_hands_on_the_base_name() {
        let connection = json!({ "id": "c1", "localFolder": folder().to_string_lossy(), "folderMode": "flat" });
        let (mut reporter, _, files, _) = reporter(Some(connection));
        reporter.report(ready(folder().join("deep").join("a.mkv"), false), &folders(), &|| json!({}));
        assert_eq!(files.lock().unwrap()[0].rel_path, "a.mkv");
    }

    #[test]
    fn an_extension_filtered_file_is_logged_and_not_handed_on() {
        let connection = json!({ "id": "c1", "localFolder": folder().to_string_lossy(), "extensions": [".mkv"] });
        let (mut reporter, lines, files, _) = reporter(Some(connection));
        let path = folder().join("notes.txt");
        reporter.report(ready(path.clone(), false), &folders(), &|| json!({}));

        assert!(files.lock().unwrap().is_empty());
        assert_eq!(
            lines.lock().unwrap()[1],
            (LogLevel::Info, format!("Skipping (extension filtered) [c1]: {}", path.display()))
        );
    }

    #[test]
    fn a_file_for_an_unknown_connection_is_skipped_with_a_warning() {
        let (mut reporter, lines, files, _) = reporter(None);
        reporter.report(ready(folder().join("a.mkv"), false), &folders(), &|| json!({}));
        assert!(files.lock().unwrap().is_empty());
        assert_eq!(lines.lock().unwrap()[1], (LogLevel::Warn, "File detected for unknown connection c1 — skipping".to_string()));
    }

    #[test]
    fn the_pending_engine_sink_logs_the_relative_path() {
        let lines: Lines = Arc::default();
        let log_lines = lines.clone();
        let mut sink = PendingEngineSink::new(Arc::new(move |level, message| log_lines.lock().unwrap().push((level, message.to_string()))));
        sink.file_ready(FileReady { connection_id: "c1".to_string(), path: folder().join("a.mkv"), rel_path: "a.mkv".to_string(), initial: false });
        assert_eq!(lines.lock().unwrap()[0], (LogLevel::Info, "Queued (pending engine): a.mkv".to_string()));
    }

    #[test]
    fn events_and_errors_use_the_electron_wording() {
        let (mut reporter, lines, _, statuses) = reporter(None);
        let id = "c1".to_string();
        let path = folder().join("a.mkv");
        for output in [
            HubOutput::Gone { connection_id: id.clone(), path: path.clone() },
            HubOutput::Deleted { connection_id: id.clone(), path: path.clone() },
            HubOutput::DirCreated { connection_id: id.clone(), path: folder().join("New") },
            HubOutput::DirDeleted { connection_id: id.clone(), path: folder().join("Old") },
            HubOutput::SourceError { connection_id: id.clone(), message: "buffer overflow".to_string() },
            HubOutput::FolderLost { connection_id: id.clone(), error: WatchError::FolderMissing { folder: folder() } },
            HubOutput::StatusChanged,
        ] {
            reporter.report(output, &folders(), &|| json!({ "c1": { "state": "error" } }));
        }
        let lines = lines.lock().unwrap();
        assert_eq!(lines[0], (LogLevel::Warn, format!("File gone before transfer: {}", path.display())));
        assert_eq!(lines[1], (LogLevel::Info, format!("File deleted [c1]: {}", path.display())));
        assert_eq!(lines[2], (LogLevel::Info, format!("Directory created [c1]: {}", folder().join("New").display())));
        assert_eq!(lines[3], (LogLevel::Info, format!("Directory deleted [c1]: {}", folder().join("Old").display())));
        assert_eq!(lines[4], (LogLevel::Error, "Watcher [c1] error: buffer overflow".to_string()));
        assert_eq!(
            lines[5],
            (LogLevel::Error, format!("Watcher [c1] stopped: Watch folder is missing: {}", folder().display()))
        );
        assert_eq!(statuses.lock().unwrap().as_slice(), [json!({ "c1": { "state": "error" } })]);
    }

    fn wait_for(lines: &Lines, needle: &str) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if lines.lock().unwrap().iter().any(|(_, line)| line.contains(needle)) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn the_service_watches_a_real_folder_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watch");
        std::fs::create_dir(&watched).unwrap();
        std::fs::write(watched.join("existing.bin"), b"old").unwrap();
        let lines: Lines = Arc::default();
        let log_lines = lines.clone();
        let log: LogFn = Arc::new(move |level, message| log_lines.lock().unwrap().push((level, message.to_string())));
        let connection = json!({ "id": "c1", "localFolder": watched.to_string_lossy() });
        let service = WatchService::spawn(ServiceDeps {
            log: log.clone(),
            emit_status: Arc::new(|_| {}),
            connection: Arc::new(move |_| Some(connection.clone())),
            sink: Box::new(PendingEngineSink::new(log)),
            already_transferred: Arc::new(|_, _| false),
        });

        service.start("c1", &watched).unwrap();
        assert_eq!(service.states_json()["c1"]["watching"], json!(true));
        assert!(wait_for(&lines, "Queued (pending engine): existing.bin"), "{:?}", lines.lock().unwrap());

        std::fs::write(watched.join("new.bin"), b"fresh").unwrap();
        assert!(wait_for(&lines, "Queued (pending engine): new.bin"), "{:?}", lines.lock().unwrap());

        std::fs::rename(&watched, dir.path().join("renamed")).unwrap();
        assert!(wait_for(&lines, "Watcher [c1] stopped: Watch folder is missing"), "{:?}", lines.lock().unwrap());
        assert_eq!(service.states_json()["c1"]["state"], json!("error"));

        service.stop("c1");
        assert_eq!(service.states_json(), json!({}));
        service.shutdown();
    }
}
