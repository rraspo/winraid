//! The folder-size scan: how big is every folder on a connection, streamed to
//! the Size view level by level. Ports the `size:` and `remote:size-*`
//! handlers of `electron/main.js`, `electron/size-tools.js` and the size
//! cache file.
//!
//! - [`tools`]: pure pieces (sizing tool choice, `du`/`diskus` commands and
//!   output parsing, `/proc/mounts` parsing, the legend entries).
//! - [`scan`]: the scanner, generic over [`crate::remote::RemoteSession`]
//!   (listing over SFTP, sizing over SSH exec) and over the session provider,
//!   emitting [`scan::SizeEvent`]s through a sink.
//! - [`cache`]: `size-cache.json` in the user-data folder.
//! - [`commands`]: the Tauri commands the renderer calls.
//!
//! Rules that hold across the module:
//!
//! - Sizing never leaves the filesystem a folder lives on: `du` runs with
//!   `-x`, a folder that is itself another filesystem's mount point is
//!   reported with status `mount` and never walked, and a fast tool that
//!   cannot stay on one filesystem is swapped for `du` below a mount.
//! - Sizing channels share the connection's SSH client, so at most
//!   [`crate::remote::limiter::SIZE_SLOTS`] size commands run at once per
//!   connection, however many scans and drills overlap.
//! - A folder that could not be sized is reported with status `failed`, never
//!   with a silent `0 B`, and the reason is logged with the folder's path.

pub mod cache;
pub mod commands;
pub mod scan;
pub mod tools;
