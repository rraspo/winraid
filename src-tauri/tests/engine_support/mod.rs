//! Shared test support for the size-scan and backup acceptance tests, built on
//! the in-memory NAS of `remote_common` (which it never changes): a session
//! wrapper whose exec channel can be gated, stalled, delayed and measured, a
//! scripted `du`/`diskus`/`/proc/mounts` responder, and collectors for the
//! events, log lines and touches the engines produce.
//!
//! A test file includes it with `mod remote_common; mod engine_support;`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::task::JoinHandle;
use winraid_lib::backup::engine::{BackupConnector, ConnectFailure};
use winraid_lib::backup::plan::BackupProgress;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::remote::downloads::SessionProvider;
use winraid_lib::remote::session::{BatchFn, ChunkFn, ProgressFn};
use winraid_lib::remote::{DirItem, ExecOutput, FileAttrs, RemoteSession, SessionError};
use winraid_lib::size::scan::{ScanOptions, SizeEvent, SizeScanner, SizeSink};
use winraid_lib::watcher::service::LogFn;

use crate::remote_common::{exited, ran, unquote_word, FakeNas};

// ---------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------

/// A one-way door: waiters pass once it is opened, whenever they arrive.
pub struct Gate {
    sender: watch::Sender<bool>,
}

impl Gate {
    pub fn new() -> Arc<Gate> {
        Arc::new(Gate { sender: watch::channel(false).0 })
    }

    pub fn open(&self) {
        self.sender.send_replace(true);
    }

    async fn pass(&self) {
        let mut receiver = self.sender.subscribe();
        let _ = receiver.wait_for(|opened| *opened).await;
    }
}

struct Counted<'a>(&'a AtomicUsize);

impl<'a> Counted<'a> {
    fn enter(counter: &'a AtomicUsize) -> Counted<'a> {
        counter.fetch_add(1, Ordering::SeqCst);
        Counted(counter)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// The session wrapper
// ---------------------------------------------------------------------------

/// The in-memory NAS with a controllable exec channel. Everything but `exec`
/// goes straight to the NAS.
pub struct ScriptedSession {
    pub nas: Arc<FakeNas>,
    gates: Mutex<Vec<(String, Arc<Gate>)>>,
    stalls: Mutex<Vec<String>>,
    delay: Mutex<Duration>,
    in_flight: AtomicUsize,
    sizing_in_flight: AtomicUsize,
    blocked: AtomicUsize,
    peak: AtomicUsize,
}

impl ScriptedSession {
    pub fn new(nas: Arc<FakeNas>) -> Arc<ScriptedSession> {
        Arc::new(ScriptedSession {
            nas,
            gates: Mutex::new(Vec::new()),
            stalls: Mutex::new(Vec::new()),
            delay: Mutex::new(Duration::ZERO),
            in_flight: AtomicUsize::new(0),
            sizing_in_flight: AtomicUsize::new(0),
            blocked: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        })
    }

    /// Holds every exec whose command contains `pattern` until the returned
    /// gate is opened.
    pub fn gate_exec(&self, pattern: &str) -> Arc<Gate> {
        let gate = Gate::new();
        self.gates.lock().unwrap().push((pattern.to_string(), gate.clone()));
        gate
    }

    /// Makes every exec whose command contains `pattern` hang for good.
    pub fn stall_exec(&self, pattern: &str) {
        self.stalls.lock().unwrap().push(pattern.to_string());
    }

    /// Every exec takes this long before it answers.
    pub fn delay_exec(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    /// The most size commands (`du`, `diskus`) that were in flight at once.
    pub fn peak_exec(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    /// Execs currently held at a gate.
    pub fn blocked_execs(&self) -> usize {
        self.blocked.load(Ordering::SeqCst)
    }

    /// Execs currently in flight, held or not.
    pub fn execs_in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// How many `exec` calls contained `needle`.
    pub fn count_commands(&self, needle: &str) -> usize {
        self.nas.commands().iter().filter(|command| command.contains(needle)).count()
    }
}

impl RemoteSession for ScriptedSession {
    async fn exec(&self, command: &str) -> Result<ExecOutput, SessionError> {
        let _flight = Counted::enter(&self.in_flight);
        // Only size commands count towards the peak: the probe and the mount
        // read are not behind the limiter.
        let sizing = command.starts_with("du ") || command.starts_with("diskus ");
        let _sizing_flight = sizing.then(|| Counted::enter(&self.sizing_in_flight));
        if sizing {
            self.peak.fetch_max(self.sizing_in_flight.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        let gate = self.gates.lock().unwrap().iter().find(|(pattern, _)| command.contains(pattern.as_str())).map(|(_, gate)| gate.clone());
        if let Some(gate) = gate {
            let _held = Counted::enter(&self.blocked);
            gate.pass().await;
        }
        let stalled = self.stalls.lock().unwrap().iter().any(|pattern| command.contains(pattern.as_str()));
        if stalled {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.nas.exec(command).await
    }

    async fn exec_streamed(&self, command: &str, on_stdout: ChunkFn<'_>) -> Result<i32, SessionError> {
        self.nas.exec_streamed(command, on_stdout).await
    }

    async fn stat(&self, path: &str) -> Result<FileAttrs, SessionError> {
        self.nas.stat(path).await
    }

    async fn read_dir(&self, path: &str) -> Result<Vec<DirItem>, SessionError> {
        self.nas.read_dir(path).await
    }

    async fn read_dir_batched(&self, path: &str, on_batch: BatchFn<'_>) -> Result<(), SessionError> {
        self.nas.read_dir_batched(path, on_batch).await
    }

    async fn mkdir(&self, path: &str) -> Result<(), SessionError> {
        self.nas.mkdir(path).await
    }

    async fn rmdir(&self, path: &str) -> Result<(), SessionError> {
        self.nas.rmdir(path).await
    }

    async fn unlink(&self, path: &str) -> Result<(), SessionError> {
        self.nas.unlink(path).await
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), SessionError> {
        self.nas.rename(from, to).await
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, SessionError> {
        self.nas.read_file(path).await
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), SessionError> {
        self.nas.write_file(path, data).await
    }

    async fn set_times(&self, path: &str, atime_secs: u64, mtime_secs: u64) -> Result<(), SessionError> {
        self.nas.set_times(path, atime_secs, mtime_secs).await
    }

    async fn download(&self, remote_path: &str, local_path: &Path, on_progress: ProgressFn<'_>) -> Result<(), SessionError> {
        self.nas.download(remote_path, local_path, on_progress).await
    }
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Hands out a fixed session per connection id; an id it does not know has
/// no session (connection refused, auth failure).
#[derive(Default)]
pub struct FixedProvider {
    sessions: Mutex<HashMap<String, Arc<ScriptedSession>>>,
    touched: Mutex<Vec<String>>,
}

impl FixedProvider {
    pub fn new() -> Arc<FixedProvider> {
        Arc::new(FixedProvider::default())
    }

    /// A provider with one connection.
    pub fn with(connection_id: &str, session: Arc<ScriptedSession>) -> Arc<FixedProvider> {
        let provider = FixedProvider::new();
        provider.add(connection_id, session);
        provider
    }

    pub fn add(&self, connection_id: &str, session: Arc<ScriptedSession>) {
        self.sessions.lock().unwrap().insert(connection_id.to_string(), session);
    }

    pub fn touched(&self) -> Vec<String> {
        self.touched.lock().unwrap().clone()
    }
}

impl SessionProvider for FixedProvider {
    type Session = ScriptedSession;

    async fn session(&self, connection_id: &str) -> Option<Arc<ScriptedSession>> {
        self.sessions.lock().unwrap().get(connection_id).cloned()
    }

    fn touch(&self, connection_id: &str) {
        self.touched.lock().unwrap().push(connection_id.to_string());
    }
}

// ---------------------------------------------------------------------------
// The scripted remote shell
// ---------------------------------------------------------------------------

type Hook = Arc<dyn Fn(&str) + Send + Sync>;

/// What the remote answers to the size scan's commands: the tool probe, the
/// mount table, `du -skx '<path>'` and `diskus -b '<path>'`. Every other
/// command is `command not found` (exit 127).
#[derive(Clone, Default)]
pub struct ExecScript {
    tools: Vec<String>,
    mounts: Option<Vec<String>>,
    sizes_kb: HashMap<String, u64>,
    du_replies: HashMap<String, Result<ExecOutput, SessionError>>,
    diskus_replies: HashMap<String, Result<ExecOutput, SessionError>>,
    probe_reply: Option<Result<ExecOutput, SessionError>>,
    hook: Option<Hook>,
}

impl ExecScript {
    /// A remote with `du` only and a mount table of just `/`.
    pub fn new() -> ExecScript {
        ExecScript { tools: vec!["du".to_string()], mounts: Some(vec!["/".to_string()]), ..ExecScript::default() }
    }

    /// The tools the probe reports as installed.
    pub fn tools(mut self, tools: &[&str]) -> ExecScript {
        self.tools = tools.iter().map(|tool| tool.to_string()).collect();
        self
    }

    /// The mount table; `cat /proc/mounts` lists these targets.
    pub fn mounts(mut self, targets: &[&str]) -> ExecScript {
        self.mounts = Some(targets.iter().map(|target| target.to_string()).collect());
        self
    }

    /// A remote without `/proc/mounts` (`cat` exits 1).
    pub fn no_mount_table(mut self) -> ExecScript {
        self.mounts = None;
        self
    }

    /// The size of a folder in kilobytes; `diskus` answers the same size in
    /// bytes.
    pub fn size_kb(mut self, path: &str, kilobytes: u64) -> ExecScript {
        self.sizes_kb.insert(path.to_string(), kilobytes);
        self
    }

    /// What `du -skx` answers for a path, instead of its size.
    pub fn du_reply(mut self, path: &str, reply: Result<ExecOutput, SessionError>) -> ExecScript {
        self.du_replies.insert(path.to_string(), reply);
        self
    }

    /// What `diskus -b` answers for a path, instead of its size.
    pub fn diskus_reply(mut self, path: &str, reply: Result<ExecOutput, SessionError>) -> ExecScript {
        self.diskus_replies.insert(path.to_string(), reply);
        self
    }

    /// What the tool probe answers, instead of the installed tools.
    pub fn probe_reply(mut self, reply: Result<ExecOutput, SessionError>) -> ExecScript {
        self.probe_reply = Some(reply);
        self
    }

    /// Called with every command before it is answered.
    pub fn on_command(mut self, hook: impl Fn(&str) + Send + Sync + 'static) -> ExecScript {
        self.hook = Some(Arc::new(hook));
        self
    }

    /// Installs the script as the NAS's SSH exec.
    pub fn install(self, nas: &FakeNas) {
        nas.on_exec(move |command| self.answer(command));
    }

    fn answer(&self, command: &str) -> Result<ExecOutput, SessionError> {
        if let Some(hook) = &self.hook {
            hook(command);
        }
        if command == "cat /proc/mounts" {
            return match &self.mounts {
                Some(targets) => {
                    let table: String = targets.iter().map(|target| format!("dev {} ext4 rw 0 0\n", target.replace(' ', "\\040"))).collect();
                    ran(&table)
                }
                None => exited(1, "cat: /proc/mounts: No such file or directory"),
            };
        }
        if command.starts_with("command -v") {
            if let Some(reply) = &self.probe_reply {
                return reply.clone();
            }
            let listed: String = self.tools.iter().map(|tool| format!("{tool}\n")).collect();
            return ran(&listed);
        }
        if let Some(rest) = command.strip_prefix("du -skx ") {
            let path = unquote_word(rest).expect("du path is one quoted word");
            if let Some(reply) = self.du_replies.get(&path) {
                return reply.clone();
            }
            return match self.sizes_kb.get(&path) {
                Some(kilobytes) => ran(&format!("{kilobytes}\t{path}\n")),
                None => exited(1, &format!("du: cannot access '{path}': No such file or directory")),
            };
        }
        if let Some(rest) = command.strip_prefix("diskus -b ") {
            let path = unquote_word(rest).expect("diskus path is one quoted word");
            if !self.tools.iter().any(|tool| tool == "diskus") {
                return exited(127, "sh: diskus: command not found");
            }
            if let Some(reply) = self.diskus_replies.get(&path) {
                return reply.clone();
            }
            return match self.sizes_kb.get(&path) {
                Some(kilobytes) => ran(&format!("{}\n", kilobytes * 1024)),
                None => exited(1, "diskus: no such directory"),
            };
        }
        exited(127, &format!("sh: {command}: command not found"))
    }
}

// ---------------------------------------------------------------------------
// Collectors and builders
// ---------------------------------------------------------------------------

/// The events a scanner emitted, in order.
#[derive(Default)]
pub struct Events {
    events: Mutex<Vec<SizeEvent>>,
}

impl Events {
    pub fn new() -> Arc<Events> {
        Arc::new(Events::default())
    }

    pub fn sink(self: &Arc<Events>) -> SizeSink {
        let events = self.clone();
        Arc::new(move |event| events.events.lock().unwrap().push(event))
    }

    pub fn all(&self) -> Vec<SizeEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    /// The events on one push channel (`size:level`, ...).
    pub fn on(&self, channel: &str) -> Vec<SizeEvent> {
        self.all().into_iter().filter(|event| event.channel() == channel).collect()
    }

    /// Every `size:level` entry emitted for `parent_path`, flattened in order.
    pub fn entries_of(&self, parent_path: &str) -> Vec<serde_json::Value> {
        self.on("size:level")
            .into_iter()
            .filter_map(|event| match event {
                SizeEvent::Level { parent_path: parent, entries, .. } if parent == parent_path => Some(entries),
                _ => None,
            })
            .flatten()
            .map(|entry| serde_json::to_value(entry).unwrap())
            .collect()
    }

    /// The last entry emitted for `path` under `parent_path`.
    pub fn final_entry(&self, parent_path: &str, path: &str) -> Option<serde_json::Value> {
        self.entries_of(parent_path).into_iter().rev().find(|entry| entry["path"] == path)
    }
}

/// The log lines a component wrote.
#[derive(Default)]
pub struct Logs {
    lines: Mutex<Vec<(String, String)>>,
}

impl Logs {
    pub fn new() -> Arc<Logs> {
        Arc::new(Logs::default())
    }

    pub fn log_fn(self: &Arc<Logs>) -> LogFn {
        let logs = self.clone();
        Arc::new(move |level: LogLevel, message: &str| {
            logs.lines.lock().unwrap().push((level.as_str().to_string(), message.to_string()))
        })
    }

    /// `(level, message)` pairs in order.
    pub fn all(&self) -> Vec<(String, String)> {
        self.lines.lock().unwrap().clone()
    }

    /// The messages logged at `level`.
    pub fn at(&self, level: &str) -> Vec<String> {
        self.all().into_iter().filter(|(line_level, _)| line_level == level).map(|(_, message)| message).collect()
    }

    pub fn any_containing(&self, level: &str, parts: &[&str]) -> bool {
        self.at(level).iter().any(|message| parts.iter().all(|part| message.contains(part)))
    }
}

/// Timings short enough for a test.
pub fn quick_options() -> ScanOptions {
    ScanOptions {
        exec_timeout: Duration::from_secs(30),
        probe_timeout: Duration::from_secs(5),
        heartbeat_interval: Duration::from_secs(3600),
    }
}

/// A scanner over one fixed provider with the default test timings.
pub fn scanner_for(provider: &Arc<FixedProvider>, events: &Arc<Events>, logs: &Arc<Logs>) -> Arc<SizeScanner<FixedProvider>> {
    scanner_with(provider, events, logs, quick_options())
}

pub fn scanner_with(
    provider: &Arc<FixedProvider>,
    events: &Arc<Events>,
    logs: &Arc<Logs>,
    options: ScanOptions,
) -> Arc<SizeScanner<FixedProvider>> {
    Arc::new(SizeScanner::with_options(provider.clone(), events.sink(), logs.log_fn(), options))
}

/// Polls `condition` every 5 ms until it holds. Fails at once, instead of
/// after the timeout, when the spawned task `running` has ended first: the
/// state the test waits for can then never be reached.
pub async fn wait_until_running<T>(running: &JoinHandle<T>, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(!running.is_finished(), "the spawned run ended before reaching the state the test waits for");
        assert!(started.elapsed() < Duration::from_secs(10), "condition not met within 10 s");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Polls until `count` execs are held at gates on `session`, while `running`
/// is still going.
pub async fn wait_for_blocked<T>(session: &ScriptedSession, count: usize, running: &JoinHandle<T>) {
    wait_until_running(running, || session.blocked_execs() >= count).await;
}

// ---------------------------------------------------------------------------
// Backup
// ---------------------------------------------------------------------------

/// Opens the same in-memory NAS for every run, or fails as told.
pub struct NasConnector {
    pub nas: Arc<FakeNas>,
    failure: Mutex<Option<ConnectFailure>>,
    connects: Mutex<Vec<String>>,
}

impl NasConnector {
    pub fn new(nas: Arc<FakeNas>) -> Arc<NasConnector> {
        Arc::new(NasConnector { nas, failure: Mutex::new(None), connects: Mutex::new(Vec::new()) })
    }

    pub fn failing(nas: Arc<FakeNas>, failure: ConnectFailure) -> Arc<NasConnector> {
        let connector = NasConnector::new(nas);
        *connector.failure.lock().unwrap() = Some(failure);
        connector
    }

    /// The connection ids runs asked for.
    pub fn connects(&self) -> Vec<String> {
        self.connects.lock().unwrap().clone()
    }
}

impl BackupConnector for NasConnector {
    type Session = FakeNas;

    async fn connect(&self, connection_id: &str) -> Result<Arc<FakeNas>, ConnectFailure> {
        self.connects.lock().unwrap().push(connection_id.to_string());
        match self.failure.lock().unwrap().clone() {
            Some(failure) => Err(failure),
            None => Ok(self.nas.clone()),
        }
    }
}

/// The `backup:progress` events a run emitted.
#[derive(Default)]
pub struct Progress {
    events: Mutex<Vec<BackupProgress>>,
}

impl Progress {
    pub fn new() -> Arc<Progress> {
        Arc::new(Progress::default())
    }

    pub fn sink(self: &Arc<Progress>) -> Arc<dyn Fn(BackupProgress) + Send + Sync> {
        let progress = self.clone();
        Arc::new(move |event| progress.events.lock().unwrap().push(event))
    }

    pub fn all(&self) -> Vec<BackupProgress> {
        self.events.lock().unwrap().clone()
    }

    /// The events about files (those with a status).
    pub fn files(&self) -> Vec<BackupProgress> {
        self.all().into_iter().filter(|event| event.file.is_some()).collect()
    }
}
