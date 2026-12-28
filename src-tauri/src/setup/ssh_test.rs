//! `ssh:test`: the connection editor's Test button.

use std::time::Duration;

use serde_json::{json, Value};

use super::{connect_within, failure_code, target_from_cfg, SetupConnector};

/// Opens a connection with the candidate `cfg`, hangs it up at once and
/// reports whether it worked. Nothing is read or written on the NAS.
///
/// Replies:
///
/// - `{ ok: true }` when the connection became ready (after `timeout` at the
///   latest) and was closed again.
/// - `{ ok: false, error }` when `cfg` fails [`super::target_from_cfg`]
///   (`error` is its message) or the connection failed (`error` is the
///   failure's message, verbatim: `All configured authentication methods
///   failed`, `Timed out while waiting for handshake`, the transport's own
///   text for an unreachable host or a refused port).
/// - The failure reply also carries `code` when [`super::failure_code`]
///   knows the failure: `HOST_KEY_CHANGED` for a pinned key that no longer
///   matches (the renderer offers to forget the saved key from it) and
///   `KEY_READ_FAILED` for an unreadable key file. Any other failure has no
///   `code` key at all.
///
/// Every connection that was opened is closed exactly once.
/// Trust-on-first-use pinning of a new host key is the connector's job.
pub async fn test_connection<C: SetupConnector>(connector: &C, cfg: &Value, timeout: Duration) -> Value {
    let target = match target_from_cfg(cfg) {
        Ok(target) => target,
        Err(message) => return json!({ "ok": false, "error": message }),
    };
    match connect_within(connector, &target, timeout).await {
        Ok(session) => {
            connector.close(session).await;
            json!({ "ok": true })
        }
        Err(failure) => match failure_code(&failure.message) {
            Some(code) => json!({ "ok": false, "error": failure.message, "code": code }),
            None => json!({ "ok": false, "error": failure.message }),
        },
    }
}
