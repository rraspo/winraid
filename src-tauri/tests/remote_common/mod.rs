//! Test support for the remote acceptance tests: an in-memory NAS that
//! implements `RemoteSession` with ssh2's semantics (the same rules as the
//! fake SFTP servers in the vitest suites), plus helpers for exec replies,
//! shell-quoting checks, collected warnings and polling.
//!
//! The fake records every call it receives, can fail any operation on any
//! path, serves very large folders lazily (so a test can see how much of a
//! listing the code under test pulled), streams exec output in chunks, and
//! can hold or break a download partway.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use winraid_lib::remote::session::{BatchFn, ChunkFn, ProgressFn};
use winraid_lib::remote::{
    DirItem, ExecOutput, FileAttrs, OpContext, RemoteSession, SessionError, SessionErrorKind,
};

pub const DIR_MODE: u32 = 0o040755;
pub const FILE_MODE: u32 = 0o100644;
pub const FAKE_UID: u32 = 1000;
pub const FAKE_GID: u32 = 100;
/// mtime (seconds) of every synthetic entry.
pub const SYNTHETIC_MTIME: u64 = 1_700_000_000;

/// Which session call a configured failure applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Stat,
    ReadDir,
    Mkdir,
    Rmdir,
    Unlink,
    /// Matched against the rename's source path.
    Rename,
    ReadFile,
    WriteFile,
    SetTimes,
    /// Fails the download before any byte is written.
    Download,
    /// Fails the download after its first quarter has been written.
    DownloadMidway,
}

#[derive(Clone)]
enum Node {
    Dir { mtime: u64 },
    File { content: Vec<u8>, mtime: u64, size: Option<u64> },
}

struct Entry {
    seq: u64,
    node: Node,
}

type Handler = Arc<dyn Fn(&str) -> Result<ExecOutput, SessionError> + Send + Sync>;

pub struct FakeNas {
    nodes: Mutex<BTreeMap<String, Entry>>,
    next_seq: AtomicU64,
    exec_handler: Mutex<Option<Handler>>,
    failures: Mutex<Vec<(Op, String, SessionError)>>,
    calls: Mutex<Vec<String>>,
    synthetic: Mutex<HashMap<String, usize>>,
    read_dir_batch: AtomicUsize,
    stream_chunk: AtomicUsize,
    items_served: AtomicUsize,
    bytes_streamed: AtomicUsize,
    gates: Mutex<HashMap<String, Arc<Notify>>>,
}

/// POSIX dirname of an absolute path: `/a` -> `/`, `/a/b` -> `/a`.
pub fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(index) => path[..index].to_string(),
        None => ".".to_string(),
    }
}

/// Last segment of a path.
pub fn name_of(path: &str) -> String {
    path.rsplit('/').next().unwrap_or("").to_string()
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Name of the synthetic entry at 1-based `index`.
pub fn synthetic_name(index: usize) -> String {
    format!("file-{index:06}.bin")
}

fn synthetic_item(index: usize) -> DirItem {
    DirItem {
        filename: synthetic_name(index),
        attrs: FileAttrs {
            mode: Some(FILE_MODE),
            size: Some(index as u64),
            uid: Some(FAKE_UID),
            gid: Some(FAKE_GID),
            atime: Some(SYNTHETIC_MTIME),
            mtime: Some(SYNTHETIC_MTIME),
        },
    }
}

fn attrs_of(node: &Node) -> FileAttrs {
    match node {
        Node::Dir { mtime } => FileAttrs {
            mode: Some(DIR_MODE),
            size: Some(4096),
            uid: Some(FAKE_UID),
            gid: Some(FAKE_GID),
            atime: Some(*mtime),
            mtime: Some(*mtime),
        },
        Node::File { content, mtime, size } => FileAttrs {
            mode: Some(FILE_MODE),
            size: Some(size.unwrap_or(content.len() as u64)),
            uid: Some(FAKE_UID),
            gid: Some(FAKE_GID),
            atime: Some(*mtime),
            mtime: Some(*mtime),
        },
    }
}

pub fn session_error(kind: SessionErrorKind, message: &str) -> SessionError {
    SessionError::new(kind, message)
}
pub fn no_such_file() -> SessionError {
    session_error(SessionErrorKind::NoSuchFile, "No such file")
}
pub fn permission_denied() -> SessionError {
    session_error(SessionErrorKind::PermissionDenied, "Permission denied")
}
pub fn failure() -> SessionError {
    session_error(SessionErrorKind::Failure, "Failure")
}
pub fn exec_refused() -> SessionError {
    session_error(SessionErrorKind::ExecRefused, "exec denied")
}
pub fn channel_lost(message: &str) -> SessionError {
    session_error(SessionErrorKind::ChannelLost, message)
}

/// A command that ran and exited 0 with `stdout`.
pub fn ran(stdout: &str) -> Result<ExecOutput, SessionError> {
    Ok(ExecOutput { code: 0, stdout: stdout.to_string(), stderr: String::new() })
}

/// A command that ran and exited `code` with `stderr`.
pub fn exited(code: i32, stderr: &str) -> Result<ExecOutput, SessionError> {
    Ok(ExecOutput { code, stdout: String::new(), stderr: stderr.to_string() })
}

impl FakeNas {
    /// An empty NAS holding only `/`, with no SSH exec until `on_exec`.
    pub fn new() -> Arc<FakeNas> {
        let nas = FakeNas {
            nodes: Mutex::new(BTreeMap::new()),
            next_seq: AtomicU64::new(0),
            exec_handler: Mutex::new(None),
            failures: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            synthetic: Mutex::new(HashMap::new()),
            read_dir_batch: AtomicUsize::new(100),
            stream_chunk: AtomicUsize::new(4096),
            items_served: AtomicUsize::new(0),
            bytes_streamed: AtomicUsize::new(0),
            gates: Mutex::new(HashMap::new()),
        };
        nas.insert("/", Node::Dir { mtime: 1 });
        Arc::new(nas)
    }

    fn insert(&self, path: &str, node: Node) {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let mut nodes = self.nodes.lock().unwrap();
        match nodes.get_mut(path) {
            Some(entry) => entry.node = node,
            None => {
                nodes.insert(path.to_string(), Entry { seq, node });
            }
        }
    }

    /// Adds a directory and any missing parents.
    pub fn dir(&self, path: &str) -> &FakeNas {
        if path != "/" && !self.exists(path) {
            self.dir(&parent_of(path));
            self.insert(path, Node::Dir { mtime: 1 });
        }
        self
    }

    /// Adds (or replaces) a file and any missing parents.
    pub fn file(&self, path: &str, content: impl AsRef<[u8]>) -> &FakeNas {
        self.file_with(path, content, 1)
    }

    pub fn file_with(&self, path: &str, content: impl AsRef<[u8]>, mtime: u64) -> &FakeNas {
        self.dir(&parent_of(path));
        self.insert(path, Node::File { content: content.as_ref().to_vec(), mtime, size: None });
        self
    }

    /// A file whose reported size is `size` whatever its (empty) content.
    pub fn file_sized(&self, path: &str, size: u64, mtime: u64) -> &FakeNas {
        self.dir(&parent_of(path));
        self.insert(path, Node::File { content: Vec::new(), mtime, size: Some(size) });
        self
    }

    pub fn set_mtime(&self, path: &str, new_mtime: u64) {
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(entry) = nodes.get_mut(path) {
            match &mut entry.node {
                Node::Dir { mtime } => *mtime = new_mtime,
                Node::File { mtime, .. } => *mtime = new_mtime,
            }
        }
    }

    /// A directory whose `count` files (`synthetic_name(1..=count)`) are
    /// generated as they are read, never stored.
    pub fn synthetic_dir(&self, path: &str, count: usize) -> &FakeNas {
        self.dir(path);
        self.synthetic.lock().unwrap().insert(path.to_string(), count);
        self
    }

    /// Gives the NAS SSH exec: every command goes to `handler`.
    pub fn on_exec<F>(&self, handler: F) -> &FakeNas
    where
        F: Fn(&str) -> Result<ExecOutput, SessionError> + Send + Sync + 'static,
    {
        *self.exec_handler.lock().unwrap() = Some(Arc::new(handler));
        self
    }

    /// Makes `op` on `path` (or on any path, with `"*"`) fail with `error`.
    pub fn fail(&self, op: Op, path: &str, error: SessionError) -> &FakeNas {
        self.failures.lock().unwrap().push((op, path.to_string(), error));
        self
    }

    fn failure_for(&self, op: Op, path: &str) -> Option<SessionError> {
        self.failures
            .lock()
            .unwrap()
            .iter()
            .find(|(failing_op, failing_path, _)| *failing_op == op && (failing_path == path || failing_path == "*"))
            .map(|(_, _, error)| error.clone())
    }

    /// Entries per `READDIR` batch (100 by default).
    pub fn set_read_dir_batch(&self, size: usize) {
        self.read_dir_batch.store(size, Ordering::SeqCst);
    }

    /// Bytes per streamed stdout chunk (4096 by default).
    pub fn set_stream_chunk(&self, size: usize) {
        self.stream_chunk.store(size, Ordering::SeqCst);
    }

    /// Holds the download of `path` after its first quarter until the
    /// returned gate is released with `notify_one`.
    pub fn gate_download(&self, path: &str) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.gates.lock().unwrap().insert(path.to_string(), gate.clone());
        gate
    }

    pub fn exists(&self, path: &str) -> bool {
        self.nodes.lock().unwrap().contains_key(path)
    }

    pub fn is_dir(&self, path: &str) -> bool {
        matches!(self.nodes.lock().unwrap().get(path).map(|entry| &entry.node), Some(Node::Dir { .. }))
    }

    pub fn is_file(&self, path: &str) -> bool {
        matches!(self.nodes.lock().unwrap().get(path).map(|entry| &entry.node), Some(Node::File { .. }))
    }

    pub fn content(&self, path: &str) -> Option<Vec<u8>> {
        match self.nodes.lock().unwrap().get(path).map(|entry| &entry.node) {
            Some(Node::File { content, .. }) => Some(content.clone()),
            _ => None,
        }
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.content(path).map(|bytes| String::from_utf8(bytes).expect("utf-8 content"))
    }

    pub fn paths(&self) -> Vec<String> {
        self.nodes.lock().unwrap().keys().cloned().collect()
    }

    pub fn files(&self) -> Vec<String> {
        self.nodes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, entry)| matches!(entry.node, Node::File { .. }))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Removes a node and everything under it, outside the session (as the
    /// vitest suites poke `sftp.nodes` directly).
    pub fn remove(&self, path: &str) {
        let prefix = format!("{path}/");
        self.nodes.lock().unwrap().retain(|key, _| key != path && !key.starts_with(&prefix));
    }

    /// Every call received, as `"<op> <args>"`: `stat /a`, `readdir /a`,
    /// `mkdir /a`, `rmdir /a`, `unlink /a`, `rename /a -> /b`, `read_file /a`,
    /// `write_file /a`, `set_times /a <atime> <mtime>`, `exec <command>`,
    /// `download /a`.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// The calls whose op is `op` (`"rename"`, `"exec"`, ...).
    pub fn calls_of(&self, op: &str) -> Vec<String> {
        let prefix = format!("{op} ");
        self.calls().into_iter().filter(|call| call.starts_with(&prefix)).collect()
    }

    /// The commands passed to `exec` and `exec_streamed`, in order.
    pub fn commands(&self) -> Vec<String> {
        self.calls_of("exec").into_iter().map(|call| call["exec ".len()..].to_string()).collect()
    }

    pub fn clear_calls(&self) {
        self.calls.lock().unwrap().clear();
    }

    /// Directory entries handed out by `read_dir` / `read_dir_batched` so far.
    pub fn items_served(&self) -> usize {
        self.items_served.load(Ordering::SeqCst)
    }

    /// Stdout bytes handed out by `exec_streamed` so far.
    pub fn bytes_streamed(&self) -> usize {
        self.bytes_streamed.load(Ordering::SeqCst)
    }

    fn log(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn run_handler(&self, command: &str) -> Result<ExecOutput, SessionError> {
        let handler = self.exec_handler.lock().unwrap().clone();
        match handler {
            Some(handler) => handler(command),
            None => Err(session_error(SessionErrorKind::ExecUnavailable, "no SSH client")),
        }
    }

    fn children(&self, path: &str) -> Result<Vec<DirItem>, SessionError> {
        let nodes = self.nodes.lock().unwrap();
        match nodes.get(path).map(|entry| &entry.node) {
            Some(Node::Dir { .. }) => {}
            _ => return Err(no_such_file()),
        }
        let mut found: Vec<(u64, DirItem)> = nodes
            .iter()
            .filter(|(key, _)| key.as_str() != path && parent_of(key) == path)
            .map(|(key, entry)| (entry.seq, DirItem { filename: name_of(key), attrs: attrs_of(&entry.node) }))
            .collect();
        found.sort_by_key(|(seq, _)| *seq);
        Ok(found.into_iter().map(|(_, item)| item).collect())
    }

    fn synthetic_count(&self, path: &str) -> Option<usize> {
        self.synthetic.lock().unwrap().get(path).copied()
    }
}

impl RemoteSession for FakeNas {
    async fn exec(&self, command: &str) -> Result<ExecOutput, SessionError> {
        self.log(format!("exec {command}"));
        self.run_handler(command)
    }

    async fn exec_streamed(&self, command: &str, on_stdout: ChunkFn<'_>) -> Result<i32, SessionError> {
        self.log(format!("exec {command}"));
        let output = self.run_handler(command)?;
        let chunk_size = self.stream_chunk.load(Ordering::SeqCst).max(1);
        for chunk in output.stdout.as_bytes().chunks(chunk_size) {
            self.bytes_streamed.fetch_add(chunk.len(), Ordering::SeqCst);
            if on_stdout(chunk).is_break() {
                return Ok(-1);
            }
        }
        Ok(output.code)
    }

    async fn stat(&self, path: &str) -> Result<FileAttrs, SessionError> {
        self.log(format!("stat {path}"));
        if let Some(error) = self.failure_for(Op::Stat, path) {
            return Err(error);
        }
        let nodes = self.nodes.lock().unwrap();
        match nodes.get(path) {
            Some(entry) => Ok(attrs_of(&entry.node)),
            None => Err(no_such_file()),
        }
    }

    async fn read_dir(&self, path: &str) -> Result<Vec<DirItem>, SessionError> {
        self.log(format!("readdir {path}"));
        if let Some(error) = self.failure_for(Op::ReadDir, path) {
            return Err(error);
        }
        let items = match self.synthetic_count(path) {
            Some(count) => (1..=count).map(synthetic_item).collect(),
            None => self.children(path)?,
        };
        self.items_served.fetch_add(items.len(), Ordering::SeqCst);
        Ok(items)
    }

    async fn read_dir_batched(&self, path: &str, on_batch: BatchFn<'_>) -> Result<(), SessionError> {
        self.log(format!("readdir {path}"));
        if let Some(error) = self.failure_for(Op::ReadDir, path) {
            return Err(error);
        }
        let batch_size = self.read_dir_batch.load(Ordering::SeqCst).max(1);
        match self.synthetic_count(path) {
            Some(count) => {
                let mut next = 1;
                while next <= count {
                    let last = (next + batch_size - 1).min(count);
                    let batch: Vec<DirItem> = (next..=last).map(synthetic_item).collect();
                    self.items_served.fetch_add(batch.len(), Ordering::SeqCst);
                    if on_batch(batch).is_break() {
                        return Ok(());
                    }
                    next = last + 1;
                }
            }
            None => {
                let items = self.children(path)?;
                for batch in items.chunks(batch_size) {
                    self.items_served.fetch_add(batch.len(), Ordering::SeqCst);
                    if on_batch(batch.to_vec()).is_break() {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    async fn mkdir(&self, path: &str) -> Result<(), SessionError> {
        self.log(format!("mkdir {path}"));
        if let Some(error) = self.failure_for(Op::Mkdir, path) {
            return Err(error);
        }
        if self.exists(path) {
            return Err(failure());
        }
        if !self.is_dir(&parent_of(path)) {
            return Err(no_such_file());
        }
        self.insert(path, Node::Dir { mtime: 1 });
        Ok(())
    }

    async fn rmdir(&self, path: &str) -> Result<(), SessionError> {
        self.log(format!("rmdir {path}"));
        if let Some(error) = self.failure_for(Op::Rmdir, path) {
            return Err(error);
        }
        if !self.is_dir(path) {
            return Err(no_such_file());
        }
        if !self.children(path)?.is_empty() {
            return Err(failure());
        }
        self.nodes.lock().unwrap().remove(path);
        Ok(())
    }

    async fn unlink(&self, path: &str) -> Result<(), SessionError> {
        self.log(format!("unlink {path}"));
        if let Some(error) = self.failure_for(Op::Unlink, path) {
            return Err(error);
        }
        if !self.is_file(path) {
            return Err(no_such_file());
        }
        self.nodes.lock().unwrap().remove(path);
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), SessionError> {
        self.log(format!("rename {from} -> {to}"));
        if let Some(error) = self.failure_for(Op::Rename, from) {
            return Err(error);
        }
        if !self.exists(from) || self.exists(to) || !self.is_dir(&parent_of(to)) {
            return Err(failure());
        }
        let prefix = format!("{from}/");
        let mut nodes = self.nodes.lock().unwrap();
        let moving: Vec<String> =
            nodes.keys().filter(|key| key.as_str() == from || key.starts_with(&prefix)).cloned().collect();
        for key in moving {
            let entry = nodes.remove(&key).expect("node present");
            nodes.insert(format!("{to}{}", &key[from.len()..]), entry);
        }
        Ok(())
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>, SessionError> {
        self.log(format!("read_file {path}"));
        if let Some(error) = self.failure_for(Op::ReadFile, path) {
            return Err(error);
        }
        self.content(path).ok_or_else(no_such_file)
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), SessionError> {
        self.log(format!("write_file {path}"));
        if let Some(error) = self.failure_for(Op::WriteFile, path) {
            return Err(error);
        }
        if !self.is_dir(&parent_of(path)) {
            return Err(no_such_file());
        }
        self.insert(path, Node::File { content: data.to_vec(), mtime: 1, size: None });
        Ok(())
    }

    async fn set_times(&self, path: &str, atime_secs: u64, mtime_secs: u64) -> Result<(), SessionError> {
        self.log(format!("set_times {path} {atime_secs} {mtime_secs}"));
        if let Some(error) = self.failure_for(Op::SetTimes, path) {
            return Err(error);
        }
        if !self.exists(path) {
            return Err(no_such_file());
        }
        self.set_mtime(path, mtime_secs);
        Ok(())
    }

    async fn download(&self, remote_path: &str, local_path: &Path, on_progress: ProgressFn<'_>) -> Result<(), SessionError> {
        self.log(format!("download {remote_path}"));
        if let Some(error) = self.failure_for(Op::Download, remote_path) {
            return Err(error);
        }
        let content = self.content(remote_path).ok_or_else(no_such_file)?;
        let midway = self.failure_for(Op::DownloadMidway, remote_path);
        // Held once, after the first quarter (see gate_download).
        let mut gate = self.gates.lock().unwrap().get(remote_path).cloned();
        let local_error = |error: std::io::Error| session_error(SessionErrorKind::Other, &error.to_string());
        std::fs::write(local_path, b"").map_err(local_error)?;
        // Read in quarters, as the downloads vitest fake does, so progress is
        // observable mid-file.
        let quarter = content.len().div_ceil(4).max(1);
        let mut position = 0;
        while position < content.len() {
            if position > 0 {
                if let Some(gate) = gate.take() {
                    gate.notified().await;
                }
                if let Some(error) = &midway {
                    return Err(error.clone());
                }
            }
            let end = (position + quarter).min(content.len());
            let mut file = OpenOptions::new().append(true).open(local_path).map_err(local_error)?;
            file.write_all(&content[position..end]).map_err(local_error)?;
            drop(file);
            position = end;
            if on_progress(position as u64).is_break() {
                return Err(session_error(SessionErrorKind::Canceled, "Download canceled"));
            }
        }
        Ok(())
    }
}

/// Warnings collected from a `WarnFn`.
#[derive(Default)]
pub struct Warnings(Mutex<Vec<String>>);

impl Warnings {
    pub fn push(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }

    pub fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

type IdFn = Box<dyn Fn() -> String + Send + Sync>;
type NowFn = Box<dyn Fn() -> i64 + Send + Sync>;
type LogFn = Box<dyn Fn(&str) + Send + Sync>;

/// The JS `deps` stand-ins: ids `entry1`, `entry2`, ...; a clock; collected
/// warnings.
pub struct TestDeps {
    new_id: IdFn,
    now: NowFn,
    warn: LogFn,
    warnings: Arc<Warnings>,
}

impl TestDeps {
    /// A fixed clock at 1_700_000_000_000.
    pub fn new() -> TestDeps {
        TestDeps::with_clock(1_700_000_000_000, 0)
    }

    /// A clock that advances by `step` before each reading, starting from
    /// `start` (so the first reading is `start + step`).
    pub fn with_clock(start: i64, step: i64) -> TestDeps {
        let counter = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(AtomicI64::new(start));
        let warnings = Arc::new(Warnings::default());
        let collected = warnings.clone();
        TestDeps {
            new_id: Box::new(move || format!("entry{}", counter.fetch_add(1, Ordering::SeqCst) + 1)),
            now: Box::new(move || clock.fetch_add(step, Ordering::SeqCst) + step),
            warn: Box::new(move |message| collected.push(message)),
            warnings,
        }
    }

    pub fn ctx<'a>(&'a self, nas: &'a FakeNas) -> OpContext<'a, FakeNas> {
        OpContext { session: nas, new_id: &*self.new_id, now: &*self.now, warn: &*self.warn }
    }

    pub fn warnings(&self) -> Vec<String> {
        self.warnings.all()
    }
}

impl Default for TestDeps {
    fn default() -> TestDeps {
        TestDeps::new()
    }
}

/// The command with every single-quoted literal removed: what the shell would
/// still evaluate. `'\''` is neutralised first, as in the vitest helper.
pub fn outside_quotes(command: &str) -> String {
    let neutral = command.replace("'\\''", "\u{0}");
    let mut result = String::new();
    let mut rest = neutral.as_str();
    while let Some(open) = rest.find('\'') {
        match rest[open + 1..].find('\'') {
            Some(close) => {
                result.push_str(&rest[..open]);
                rest = &rest[open + 1 + close + 1..];
            }
            None => break,
        }
    }
    result.push_str(rest);
    result
}

/// Reads one shell word made only of single-quoted spans and `\'` escapes,
/// as a POSIX shell would, returning its value; `None` when any character
/// sits outside a quoted span (other than the `\'` escape) or a quote is
/// left open.
pub fn unquote_word(word: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = word.chars();
    let mut any = false;
    while let Some(character) = chars.next() {
        any = true;
        match character {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(inner) => value.push(inner),
                    None => return None,
                }
            },
            '\\' => match chars.next() {
                Some('\'') => value.push('\''),
                _ => return None,
            },
            _ => return None,
        }
    }
    if any {
        Some(value)
    } else {
        None
    }
}

/// `count` widened find lines for `file-000001.bin` onwards.
pub fn find_lines(count: usize) -> String {
    let mut out = String::with_capacity(count * 64);
    for index in 1..=count {
        out.push_str(&format!(
            "f\t{index}\t1700000000\t{}\t644\tnas\tusers\t{FAKE_UID}\t{FAKE_GID}\t\n",
            synthetic_name(index)
        ));
    }
    out
}

/// Polls `condition` every 5 ms, panicking after 10 s.
pub async fn wait_until(mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        if started.elapsed() > Duration::from_secs(10) {
            panic!("condition not met within 10 s");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
