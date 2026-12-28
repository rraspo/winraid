//! The real filesystem behind the hub's injected traits: a notify-based
//! [`EventSource`] (ReadDirectoryChangesW on Windows, recursive), a
//! `std::fs` [`DirLister`], a metadata [`SizeProbe`] and a monotonic
//! [`Clock`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::hub::{DirEntry, DirLister, EntryKind, EventSource, FsEvent};
use super::stability::{Clock, SizeProbe};

/// Monotonic time since the clock was made.
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock { origin: Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Lists a directory with `std::fs::read_dir`. Links count as `Other`, so a
/// junction or symlink is never followed (the Electron build's scan skips
/// them the same way).
pub struct FsLister;

impl DirLister for FsLister {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntry>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(dir)? {
            let Ok(entry) = entry else { continue };
            let kind = match entry.file_type() {
                Ok(kind) if kind.is_file() => EntryKind::File,
                Ok(kind) if kind.is_dir() => EntryKind::Dir,
                _ => EntryKind::Other,
            };
            entries.push(DirEntry { name: entry.file_name().to_string_lossy().into_owned(), kind });
        }
        Ok(entries)
    }
}

/// Windows' "the file is in use by another process" errors.
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// Reads a file's size from its metadata. A sharing or lock violation (a
/// file held open exclusively while it is written) comes back as
/// `ResourceBusy`, so the tracker treats it as "not stable yet"; a missing
/// file stays `NotFound`.
pub struct FsSizeProbe;

impl SizeProbe for FsSizeProbe {
    fn size(&self, path: &Path) -> io::Result<u64> {
        fs::metadata(path).map(|metadata| metadata.len()).map_err(busy_if_locked)
    }
}

fn busy_if_locked(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) if cfg!(windows) => {
            io::Error::new(io::ErrorKind::ResourceBusy, error.to_string())
        }
        _ => error,
    }
}

/// What a [`NotifySource`] has received and not yet handed to the hub, shared
/// with notify's callback thread and with the driver (which pushes
/// `RootRemoved` when its own check finds the folder gone).
pub struct SourceQueue {
    events: Mutex<Vec<FsEvent>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl SourceQueue {
    /// `wake` is called after events arrive, from whichever thread pushed.
    pub fn new(wake: Box<dyn Fn() + Send + Sync>) -> Arc<SourceQueue> {
        Arc::new(SourceQueue { events: Mutex::new(Vec::new()), wake })
    }

    pub fn push(&self, events: Vec<FsEvent>) {
        if events.is_empty() {
            return;
        }
        if let Ok(mut queue) = self.events.lock() {
            queue.extend(events);
        }
        (self.wake)();
    }

    fn take(&self) -> Vec<FsEvent> {
        self.events.lock().map(|mut queue| std::mem::take(&mut *queue)).unwrap_or_default()
    }
}

/// An event source over notify's recommended watcher, recursive.
pub struct NotifySource {
    queue: Arc<SourceQueue>,
    watcher: Option<RecommendedWatcher>,
}

impl NotifySource {
    pub fn new(queue: Arc<SourceQueue>) -> NotifySource {
        NotifySource { queue, watcher: None }
    }
}

impl EventSource for NotifySource {
    fn open(&mut self, root: &Path) -> io::Result<()> {
        if !root.is_dir() {
            return Err(match fs::metadata(root) {
                Ok(_) => io::Error::new(io::ErrorKind::InvalidInput, "not a folder"),
                Err(error) => error,
            });
        }
        let queue = self.queue.clone();
        let watched = root.to_path_buf();
        let mut renames = Renames::default();
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let events = match result {
                Ok(event) => translate(&watched, &event, &mut renames, |path| path.is_dir()),
                Err(error) => vec![FsEvent::Error { kind: notify_error_kind(&error), message: error.to_string() }],
            };
            queue.push(events);
        })
        .map_err(to_io_error)?;
        watcher.watch(root, RecursiveMode::Recursive).map_err(to_io_error)?;
        self.watcher = Some(watcher);
        Ok(())
    }

    fn drain(&mut self) -> Vec<FsEvent> {
        self.queue.take()
    }

    fn close(&mut self) {
        self.watcher = None;
    }
}

fn notify_error_kind(error: &notify::Error) -> io::ErrorKind {
    match &error.kind {
        notify::ErrorKind::Io(inner) => inner.kind(),
        notify::ErrorKind::PathNotFound => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    }
}

fn to_io_error(error: notify::Error) -> io::Error {
    io::Error::new(notify_error_kind(&error), error.to_string())
}

/// The old name of a rename whose new name has not arrived yet. Windows
/// reports the two halves of a rename as separate events.
#[derive(Default)]
pub struct Renames {
    from: Option<PathBuf>,
}

/// Turns one notify event into hub events. Windows does not say whether a
/// path is a file or a folder, so `is_dir` is asked for paths that still
/// exist; a removed path is reported as a file (the hub forgets the path
/// itself, and a deleted folder's files arrive as their own removals).
pub fn translate<F: Fn(&Path) -> bool>(root: &Path, event: &Event, renames: &mut Renames, is_dir: F) -> Vec<FsEvent> {
    let mut out = Vec::new();
    if event.need_rescan() {
        out.push(FsEvent::Error {
            kind: io::ErrorKind::Other,
            message: "the change buffer overflowed; some changes may have been missed".to_string(),
        });
    }
    let first = event.paths.first().cloned();
    let rename_to = matches!(event.kind, EventKind::Modify(ModifyKind::Name(RenameMode::To)));
    // An old name left waiting is a move out of the tree, unless this event
    // is its new name.
    if !rename_to {
        if let Some(from) = renames.from.take() {
            out.push(removed(root, from));
        }
    }
    match event.kind {
        EventKind::Create(_) => {
            if let Some(path) = first {
                out.push(if is_dir(&path) { FsEvent::DirCreated(path) } else { FsEvent::Created(path) });
            }
        }
        EventKind::Remove(_) => {
            if let Some(path) = first {
                out.push(removed(root, path));
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => renames.from = first,
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            if let Some(to) = first {
                let to_dir = is_dir(&to);
                out.push(match (renames.from.take(), to_dir) {
                    (Some(from), true) => FsEvent::DirRenamed { from, to },
                    (Some(from), false) => FsEvent::Renamed { from, to },
                    (None, true) => FsEvent::DirCreated(to),
                    (None, false) => FsEvent::Created(to),
                });
            }
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
            if let (Some(from), Some(to)) = (event.paths.first(), event.paths.get(1)) {
                let (from, to) = (from.clone(), to.clone());
                out.push(if is_dir(&to) { FsEvent::DirRenamed { from, to } } else { FsEvent::Renamed { from, to } });
            }
        }
        EventKind::Modify(_) => {
            // A folder's own modified event only means its listing changed.
            if let Some(path) = first.filter(|path| path != root && !is_dir(path)) {
                out.push(FsEvent::Modified(path));
            }
        }
        _ => {}
    }
    out
}

fn removed(root: &Path, path: PathBuf) -> FsEvent {
    if path == root {
        FsEvent::RootRemoved
    } else {
        FsEvent::Removed(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, RemoveKind};

    fn root() -> PathBuf {
        std::env::temp_dir().join("watch-root")
    }

    fn event(kind: EventKind, path: &Path) -> Event {
        Event::new(kind).add_path(path.to_path_buf())
    }

    fn run(events: &[Event], dirs: &[&Path]) -> Vec<FsEvent> {
        let mut renames = Renames::default();
        events
            .iter()
            .flat_map(|event| translate(&root(), event, &mut renames, |path| dirs.contains(&path)))
            .collect()
    }

    #[test]
    fn a_created_file_or_folder_is_told_apart_by_asking_the_filesystem() {
        let file = root().join("a.mkv");
        let folder = root().join("Album");
        let out = run(
            &[event(EventKind::Create(CreateKind::Any), &file), event(EventKind::Create(CreateKind::Any), &folder)],
            &[folder.as_path()],
        );
        assert_eq!(out, vec![FsEvent::Created(file), FsEvent::DirCreated(folder)]);
    }

    #[test]
    fn a_modified_folder_is_dropped_and_a_modified_file_is_kept() {
        let file = root().join("a.mkv");
        let folder = root().join("Album");
        let out = run(
            &[
                event(EventKind::Modify(ModifyKind::Any), &folder),
                event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), &file),
                event(EventKind::Modify(ModifyKind::Any), &root()),
            ],
            &[folder.as_path(), root().as_path()],
        );
        assert_eq!(out, vec![FsEvent::Modified(file)]);
    }

    #[test]
    fn the_two_halves_of_a_rename_become_one_rename() {
        let from = root().join("draft.mkv");
        let to = root().join("final.mkv");
        let out = run(
            &[
                event(EventKind::Modify(ModifyKind::Name(RenameMode::From)), &from),
                event(EventKind::Modify(ModifyKind::Name(RenameMode::To)), &to),
            ],
            &[],
        );
        assert_eq!(out, vec![FsEvent::Renamed { from, to }]);
    }

    #[test]
    fn a_renamed_folder_is_a_folder_rename() {
        let from = root().join("Season 1");
        let to = root().join("Season One");
        let out = run(
            &[
                event(EventKind::Modify(ModifyKind::Name(RenameMode::From)), &from),
                event(EventKind::Modify(ModifyKind::Name(RenameMode::To)), &to),
            ],
            &[to.as_path()],
        );
        assert_eq!(out, vec![FsEvent::DirRenamed { from, to }]);
    }

    #[test]
    fn a_move_out_of_the_tree_is_a_removal_and_a_move_in_is_a_creation() {
        let gone = root().join("gone.mkv");
        let arrived = root().join("arrived.mkv");
        let out = run(
            &[
                event(EventKind::Modify(ModifyKind::Name(RenameMode::From)), &gone),
                event(EventKind::Create(CreateKind::Any), &root().join("x.mkv")),
                event(EventKind::Modify(ModifyKind::Name(RenameMode::To)), &arrived),
            ],
            &[],
        );
        assert_eq!(out, vec![FsEvent::Removed(gone), FsEvent::Created(root().join("x.mkv")), FsEvent::Created(arrived)]);
    }

    #[test]
    fn removing_the_watched_folder_is_root_removed() {
        let out = run(&[event(EventKind::Remove(RemoveKind::Any), &root())], &[]);
        assert_eq!(out, vec![FsEvent::RootRemoved]);
        let file = root().join("a.mkv");
        assert_eq!(run(&[event(EventKind::Remove(RemoveKind::Any), &file)], &[]), vec![FsEvent::Removed(file)]);
    }

    #[test]
    fn an_overflowed_buffer_is_reported_as_a_source_error() {
        let overflow = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        let out = run(&[overflow], &[]);
        assert!(matches!(out.as_slice(), [FsEvent::Error { .. }]));
    }

    #[test]
    fn the_size_probe_reads_the_file_length_and_reports_a_missing_file_as_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, [0u8; 42]).unwrap();
        assert_eq!(FsSizeProbe.size(&path).unwrap(), 42);
        assert_eq!(FsSizeProbe.size(&dir.path().join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_lister_names_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), b"x").unwrap();
        fs::create_dir(dir.path().join("Sub")).unwrap();
        let mut listed = FsLister.list(dir.path()).unwrap();
        listed.sort_by(|left, right| left.name.cmp(&right.name));
        assert_eq!(
            listed,
            vec![
                DirEntry { name: "Sub".to_string(), kind: EntryKind::Dir },
                DirEntry { name: "a.bin".to_string(), kind: EntryKind::File },
            ]
        );
    }

    #[test]
    fn opening_a_missing_folder_fails_with_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = NotifySource::new(SourceQueue::new(Box::new(|| {})));
        assert_eq!(source.open(&dir.path().join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_real_folder_delivers_a_created_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = NotifySource::new(SourceQueue::new(Box::new(|| {})));
        source.open(dir.path()).unwrap();
        let file = dir.path().join("hello.txt");
        fs::write(&file, b"hi").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline && !seen.iter().any(|event| matches!(event, FsEvent::Created(path) | FsEvent::Modified(path) if path.file_name() == file.file_name())) {
            seen.extend(source.drain());
            std::thread::sleep(Duration::from_millis(20));
        }
        source.close();
        assert!(
            seen.iter().any(|event| matches!(event, FsEvent::Created(path) | FsEvent::Modified(path) if path.file_name() == file.file_name())),
            "{seen:?}"
        );
    }
}
