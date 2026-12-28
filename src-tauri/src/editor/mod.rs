//! The text and image editors' file access and the folder checkout: the
//! `remote:read-file`, `remote:write-file`, `remote:write-file-binary` and
//! `remote:checkout` handlers of `electron/main.js`.
//!
//! Like the rest of [`crate::remote`], every function is generic over
//! [`crate::remote::RemoteSession`] and checks each remote path with
//! [`crate::config::validate_remote_path`] before any session call; a refused
//! path fails with `Invalid remote path` and touches nothing. The Tauri
//! commands add what needs the app (pooled session, `Connection unavailable`,
//! logging, the activity feed).

pub mod checkout;
pub(crate) mod commands;
pub mod files;
