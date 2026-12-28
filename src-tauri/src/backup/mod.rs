//! The incremental backup: pulls chosen NAS folders into a local folder over
//! SFTP, downloading only what changed. Ports the `backup:run` and
//! `backup:cancel` handlers and their helpers of `electron/main.js`.
//!
//! - [`plan`]: pure decisions and payloads (request validation, where a file
//!   lands locally, the skip rule, stats, progress payloads).
//! - [`engine`]: the run itself, generic over [`crate::remote::RemoteSession`]
//!   and a connector, emitting progress through a sink.
//! - [`commands`]: the Tauri commands the renderer calls.
//!
//! What a run does, unchanged from the Electron build:
//!
//! - Each source folder is mirrored under `<localDest>/<source's last
//!   segment>/<relative path>`; a source with no last segment (`/`) uses
//!   `backup`. Names starting with `.` are skipped.
//! - A file is skipped when the local copy has the same size and the same
//!   modification time (whole seconds, one second of tolerance; a remote
//!   mtime of 0 compares by size alone). A downloaded file gets the remote's
//!   modification time so the next run skips it.
//! - Every outcome is counted in the run's stats and reported through
//!   `backup:progress` events; a run that is cancelled still returns its
//!   stats.

pub mod commands;
pub mod engine;
pub mod plan;
