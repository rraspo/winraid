//! The Activity entries the engine pushes and the keys it uses to keep two
//! jobs from writing one remote file (`remoteTargets`, `uploadDestDir` in
//! `electron/transfer/engine.js`). Connection records are the config's JSON.

use serde_json::Value;

use super::queue_data::Job;

/// The remote files a job may write, as lower-cased keys: the path it is for
/// (`rel_path`, else the filename) and, when set, the one it resolved to
/// (`target_rel_path`). Each key is
/// `<server>\0<base>/<rel>` with backslashes turned into slashes and repeated
/// slashes collapsed, lower-cased because an SMB share is case-insensitive
/// (over-matching only makes two jobs take turns). `<base>` is the job's
/// `remote_dest`, else the connection's SFTP or SMB `remotePath`, else empty.
/// `<server>` is `sftp:<host>:<port or 22>`, `smb:<host>:<share>`, or
/// `id:<connection id>` for a connection that is missing or of another
/// type, so two configured connections pointing at one share also never
/// write one file at once.
pub fn remote_targets(_connection: Option<&Value>, _job: &Job) -> Vec<String> {
    todo!("remote_targets")
}

/// The remote folder a job's file lands in, for the upload entry's navigation
/// target: `remote_dest` (else the connection's remote path, else empty)
/// joined with `rel_path` (else the filename), repeated slashes collapsed,
/// cut at the last slash; `/` when nothing is left.
pub fn upload_dest_dir(_connection: Option<&Value>, _job: &Job) -> String {
    todo!("upload_dest_dir")
}

/// The entry for a finished upload:
/// `{ type: "upload", level: "info", connectionId, title: "Uploaded <name>",
/// detail: <dest dir>, nav: { kind: "remote", path: <dest dir>, highlight:
/// <name> } }` (see [`crate::desktop::activity_format`]); `name` is the landed
/// name.
pub fn upload_success_entry(_connection: Option<&Value>, _job: &Job, _landed_name: &str) -> Value {
    todo!("upload_success_entry")
}

/// The entry for a failed upload:
/// `{ type: "upload", level: "error", connectionId, title: "Upload failed",
/// detail: <message>, nav: null }`.
pub fn upload_failure_entry(_job: &Job, _message: &str) -> Value {
    todo!("upload_failure_entry")
}
