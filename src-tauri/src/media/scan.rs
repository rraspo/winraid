//! The media scan behind Play: a breadth-first walk of a remote folder that
//! streams the images and videos it finds to the renderer
//! (`remote:media-scan`, `remote:media-cancel` in `electron/main.js`; the walk
//! itself is [`crate::remote::sftp_helpers::media_walk`]).

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::remote::sftp_helpers::MediaFile;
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
        todo!("shape the scan event")
    }
}

/// The scans in flight, one per connection.
#[derive(Default)]
pub struct MediaScans {
    #[allow(dead_code)]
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
        _connection_id: &str,
        _session: Option<&S>,
        _root: &str,
        _recursive: Option<bool>,
        _now_ms: &(dyn Fn() -> u64 + Send + Sync),
        _emit: &mut (dyn FnMut(ScanEvent) + Send),
    ) -> Value {
        todo!("run a media scan")
    }

    /// Stops the connection's scan. `{ ok: true }` (also when none is
    /// running), `{ ok: false }` for a blank id.
    pub fn cancel(&self, _connection_id: &str) -> Value {
        todo!("cancel a media scan")
    }
}
