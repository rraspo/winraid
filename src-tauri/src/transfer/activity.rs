//! The Activity entries the engine pushes and the keys it uses to keep two
//! jobs from writing one remote file (`remoteTargets`, `uploadDestDir` in
//! `electron/transfer/engine.js`). Connection records are the config's JSON.

use serde_json::{json, Value};

use super::queue_data::Job;
use crate::desktop::activity_format::activity_entry;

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
pub fn remote_targets(connection: Option<&Value>, job: &Job) -> Vec<String> {
    let base = remote_base(connection, job);
    let server = match connection {
        Some(record) if record.get("sftp").is_some_and(|sftp| !sftp.is_null()) => {
            let sftp = &record["sftp"];
            // `port || 22`: a missing, empty or zero port means 22.
            let port = Some(text_of(sftp.get("port"))).filter(|port| !port.is_empty() && port != "0");
            format!("sftp:{}:{}", text_of(sftp.get("host")), port.unwrap_or_else(|| "22".to_string()))
        }
        Some(record) if record.get("smb").is_some_and(|smb| !smb.is_null()) => {
            let smb = &record["smb"];
            format!("smb:{}:{}", text_of(smb.get("host")), text_of(smb.get("share")))
        }
        _ => format!("id:{}", job.connection_id.as_deref().unwrap_or("null")),
    };
    let own = job_rel_path(job);
    std::iter::once(own.to_string())
        .chain(job.target_rel_path.clone())
        .map(|rel| remote_target_key(&server, base, &rel))
        .collect()
}

/// The job's own rel path; a job read from a file that lacks one falls back
/// to its file name, as `relPath ?? filename` does.
fn job_rel_path(job: &Job) -> &str {
    if job.rel_path.is_empty() {
        &job.filename
    } else {
        &job.rel_path
    }
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// `job.remoteDest ?? sftp.remotePath ?? smb.remotePath ?? ''`.
fn remote_base<'a>(connection: Option<&'a Value>, job: &'a Job) -> &'a str {
    if let Some(dest) = job.remote_dest.as_deref() {
        return dest;
    }
    let remote_path = |block: &str| connection?.get(block)?.get("remotePath")?.as_str();
    remote_path("sftp").or_else(|| remote_path("smb")).unwrap_or("")
}

fn remote_target_key(server: &str, base: &str, rel: &str) -> String {
    let path = collapse_slashes(&format!("{base}/{rel}").replace('\\', "/"));
    format!("{server}\0{path}").to_lowercase()
}

/// Repeated slashes reduced to one.
pub(super) fn collapse_slashes(path: &str) -> String {
    let mut collapsed = String::with_capacity(path.len());
    let mut previous_slash = false;
    for character in path.chars() {
        let slash = character == '/';
        if !(slash && previous_slash) {
            collapsed.push(character);
        }
        previous_slash = slash;
    }
    collapsed
}

/// The remote folder a job's file lands in, for the upload entry's navigation
/// target: `remote_dest` (else the connection's remote path, else empty)
/// joined with `rel_path` (else the filename), repeated slashes collapsed,
/// cut at the last slash; `/` when nothing is left.
pub fn upload_dest_dir(connection: Option<&Value>, job: &Job) -> String {
    let full = collapse_slashes(&format!("{}/{}", remote_base(connection, job), job_rel_path(job)));
    match full.rfind('/') {
        Some(slash) if slash > 0 => full[..slash].to_string(),
        _ => "/".to_string(),
    }
}

/// The entry for a finished upload:
/// `{ type: "upload", level: "info", connectionId, title: "Uploaded <name>",
/// detail: <dest dir>, nav: { kind: "remote", path: <dest dir>, highlight:
/// <name> } }` (see [`crate::desktop::activity_format`]); `name` is the landed
/// name.
pub fn upload_success_entry(connection: Option<&Value>, job: &Job, landed_name: &str) -> Value {
    let payload = json!({ "name": landed_name, "destDir": upload_dest_dir(connection, job) });
    activity_entry("upload", job.connection_id.as_deref(), &payload, "info", None)
}

/// The entry for a failed upload:
/// `{ type: "upload", level: "error", connectionId, title: "Upload failed",
/// detail: <message>, nav: null }`.
pub fn upload_failure_entry(job: &Job, message: &str) -> Value {
    activity_entry("upload", job.connection_id.as_deref(), &json!({}), "error", Some(message))
}
