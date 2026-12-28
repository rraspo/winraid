//! The media scan behind Play: a breadth-first walk of a remote folder that
//! streams the images and videos it finds to the renderer
//! (`remote:media-scan`, `remote:media-cancel` in `electron/main.js`; the walk
//! itself is [`crate::remote::sftp_helpers::media_walk`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::remote::sftp_helpers::{media_walk, MediaFile, MediaWalkOptions, WalkError};
use crate::remote::{RemoteSession, SessionErrorKind};

/// What a scan tells the renderer, as events.
#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    /// `media:found` `{ files: [{ path, size, mtime, type }] }`.
    Found { files: Vec<MediaFile> },
    /// `media:done` `{ totalMatches, durationMs }`.
    Done { total_matches: usize, duration_ms: u64 },
    /// `media:error` `{ path, code, msg }`; `code` is the SFTP status number
    /// (`NoSuchFile` 2, `PermissionDenied` 3, `Failure` 4) or `null`.
    Error { path: String, code: Option<SessionErrorKind>, msg: String },
}

impl ScanEvent {
    /// The channel and payload the renderer receives.
    pub fn to_event(&self) -> (&'static str, Value) {
        match self {
            ScanEvent::Found { files } => ("media:found", json!({ "files": files })),
            ScanEvent::Done { total_matches, duration_ms } => {
                ("media:done", json!({ "totalMatches": total_matches, "durationMs": duration_ms }))
            }
            ScanEvent::Error { path, code, msg } => {
                let status = match code {
                    Some(SessionErrorKind::NoSuchFile) => Some(2),
                    Some(SessionErrorKind::PermissionDenied) => Some(3),
                    Some(SessionErrorKind::Failure) => Some(4),
                    _ => None,
                };
                ("media:error", json!({ "path": path, "code": status, "msg": msg }))
            }
        }
    }
}

/// The scans in flight, one per connection.
#[derive(Default)]
pub struct MediaScans {
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl MediaScans {
    pub fn new() -> MediaScans {
        MediaScans::default()
    }

    /// Scans `root` on the connection's session and emits the events. The
    /// reply is `{ ok: true }` when the walk ran, else `{ ok: false, error }`:
    ///
    /// - `connection_id` empty or blank: `Invalid connectionId`; `root` not a
    ///   valid remote path: `Invalid remote path`. Nothing is started and any
    ///   scan already running for the connection is left alone.
    /// - A scan already running for the connection is canceled first; its
    ///   events stop at once (it emits no `Done`), only the newest scan's
    ///   events are ever emitted.
    /// - `session` is `None`: `Connection unavailable`, nothing emitted, the
    ///   connection holds no scan afterwards.
    /// - Otherwise the walk runs (`recursive` defaults to true; false reads
    ///   only the root), each batch is a `Found`, each unreadable folder an
    ///   `Error` (the walk goes on), and when the walk ends `Done` carries the
    ///   number of files found and the milliseconds since the start by
    ///   `now_ms`. A scan canceled with [`MediaScans::cancel`] ends with a
    ///   `Done` too (the files found so far); a superseded one does not.
    pub async fn scan<S: RemoteSession>(
        &self,
        connection_id: &str,
        session: Option<&S>,
        root: &str,
        recursive: Option<bool>,
        now_ms: &(dyn Fn() -> u64 + Send + Sync),
        emit: &mut (dyn FnMut(ScanEvent) + Send),
    ) -> Value {
        if connection_id.trim().is_empty() {
            return json!({ "ok": false, "error": "Invalid connectionId" });
        }
        if !crate::remote::is_valid_remote_path(root) || root.chars().any(char::is_control) {
            return json!({ "ok": false, "error": "Invalid remote path" });
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let superseded = self.replace(connection_id, &cancel);
        drop(superseded);
        let Some(session) = session else {
            self.forget(connection_id, &cancel);
            return json!({ "ok": false, "error": "Connection unavailable" });
        };

        let started = now_ms();
        let is_current = || self.is_current(connection_id, &cancel);
        let sink = Mutex::new(emit);
        let found = AtomicUsize::new(0);
        let options = MediaWalkOptions {
            recursive: recursive.unwrap_or(true),
            cancel: Some(cancel.clone()),
            ..MediaWalkOptions::default()
        };
        let emit_event = |event: ScanEvent| {
            if is_current() {
                let mut sink = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                (*sink)(event);
            }
        };
        media_walk(
            session,
            root,
            options,
            &mut |files: Vec<MediaFile>| {
                found.fetch_add(files.len(), Ordering::SeqCst);
                emit_event(ScanEvent::Found { files });
            },
            &mut |error: WalkError| {
                emit_event(ScanEvent::Error { path: error.path, code: error.code, msg: error.msg });
            },
        )
        .await;

        emit_event(ScanEvent::Done {
            total_matches: found.load(Ordering::SeqCst),
            duration_ms: now_ms().saturating_sub(started),
        });
        self.forget(connection_id, &cancel);
        json!({ "ok": true })
    }

    /// Stops the connection's scan. `{ ok: true }` (also when none is
    /// running), `{ ok: false }` for a blank id.
    pub fn cancel(&self, connection_id: &str) -> Value {
        if connection_id.trim().is_empty() {
            return json!({ "ok": false });
        }
        if let Some(flag) = self.lock().get(connection_id) {
            flag.store(true, Ordering::SeqCst);
        }
        json!({ "ok": true })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<AtomicBool>>> {
        self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers `flag` as the connection's scan and stops the one it replaces.
    fn replace(&self, connection_id: &str, flag: &Arc<AtomicBool>) -> Option<Arc<AtomicBool>> {
        let previous = self.lock().insert(connection_id.to_string(), flag.clone());
        if let Some(previous) = &previous {
            previous.store(true, Ordering::SeqCst);
        }
        previous
    }

    /// Whether `flag` is still the connection's scan, that is, not replaced by
    /// a newer one (whose events then are the only ones that count).
    fn is_current(&self, connection_id: &str, flag: &Arc<AtomicBool>) -> bool {
        self.lock().get(connection_id).is_some_and(|current| Arc::ptr_eq(current, flag))
    }

    fn forget(&self, connection_id: &str, flag: &Arc<AtomicBool>) {
        let mut running = self.lock();
        if running.get(connection_id).is_some_and(|current| Arc::ptr_eq(current, flag)) {
            running.remove(connection_id);
        }
    }
}
