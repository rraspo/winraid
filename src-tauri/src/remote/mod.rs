//! The remote browser and its file operations: listing, entry attributes,
//! move, copy, delete, the per-connection trash, tree walks, downloads, the
//! cut/copy clipboard and the local-file helpers behind the `remote:`,
//! `local:`, `clipboard:` and `downloads:` handlers of `electron/main.js`.
//!
//! Layout:
//!
//! - Pure, network-free pieces (path guard, shell quoting, remote path
//!   shaping, trash naming, listing parse/sort, entry-info parsing, clipboard
//!   state, download bookkeeping, the channel limiter) are plain functions
//!   and types, each mirroring a named JS function.
//! - Everything that touches the NAS is generic over [`RemoteSession`], so the
//!   same code runs over russh and over the acceptance tests' in-memory fake.
//!
//! Contract shared by every operation here:
//!
//! - Remote paths are POSIX strings. Every path the renderer hands in is
//!   checked with [`crate::config::validate_remote_path`] before any session
//!   call; a refused path fails with `"Invalid remote path"` and touches
//!   nothing.
//! - A path is only ever put on a command line through
//!   [`shell_quote::sh_quote`]; a path that cannot be quoted (control
//!   characters) never reaches a shell.
//! - Result types serialise (serde) to exactly the payloads the JS functions
//!   return today, so the Tauri commands can hand them to the renderer as is.
//! - Error messages are the user-facing text the Electron build shows.

pub mod clipboard;
pub mod downloads;
pub mod entry_info;
pub mod limiter;
pub mod listing;
pub mod local;
pub mod ops;
pub mod path_guard;
pub mod paths;
pub mod remote_trash;
pub mod session;
pub mod sftp_helpers;
pub mod shell_quote;
pub mod trash;
pub mod tree;

pub use session::{
    DirItem, ExecOutput, FileAttrs, RemoteSession, SessionError, SessionErrorKind, S_IFDIR, S_IFLNK, S_IFMT,
    S_IFREG,
};

/// Why a remote operation failed. `Display` is the message the renderer
/// shows (`{ ok: false, error }` in the JS handlers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// A session call failed; displays the session's own message.
    Session(SessionError),
    /// The operation refused its input or its state before (or instead of)
    /// touching the NAS: `"Invalid remote path"`, `"Invalid trash entry"`,
    /// `"That item is already in the trash"`, and the like.
    Refused(String),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteError::Session(error) => formatter.write_str(&error.message),
            RemoteError::Refused(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for RemoteError {}

impl From<SessionError> for RemoteError {
    fn from(error: SessionError) -> RemoteError {
        RemoteError::Session(error)
    }
}

/// Logs a warning line (`warn(message)` in the JS deps).
pub type WarnFn<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// What a remote write needs beyond the session, as the JS `deps` object
/// `{ sftp, exec, move, newId, now, warn }` carries it. The session plays
/// `sftp` and `exec`; the move is always [`ops::move_remote_path`] over that
/// same session.
pub struct OpContext<'a, S: RemoteSession> {
    pub session: &'a S,
    /// A fresh unique id for a trash entry (`randomUUID` in production).
    pub new_id: &'a (dyn Fn() -> String + Send + Sync),
    /// Milliseconds since the epoch (`Date.now`).
    pub now: &'a (dyn Fn() -> i64 + Send + Sync),
    pub warn: WarnFn<'a>,
}
