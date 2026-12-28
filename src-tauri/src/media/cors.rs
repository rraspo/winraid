//! CORS for the protocol. The renderer page (`http://tauri.localhost` or the
//! dev server) is a different origin from `http://nas-stream.localhost`;
//! without these headers an image or video still displays but is opaque:
//! drawing it into a canvas taints the canvas (snapshots, crops, rotations
//! and video stills cannot export) and `fetch()` from the page is refused
//! (PDF preview). Requests carry no credentials, so a wildcard is enough.
//! Mirrors `electron/nas-stream-cors.js`.

use super::response::MediaResponse;

/// The `Access-Control-Expose-Headers` value, in this order.
pub const EXPOSED_HEADERS: &str = "Content-Range, Content-Length, Accept-Ranges, Content-Type";

/// Adds the CORS headers to a reply of any status (a failed load must be
/// readable by the page too): `Access-Control-Allow-Origin: *` and
/// `Access-Control-Expose-Headers` ([`EXPOSED_HEADERS`]). Every other header,
/// the status and the body are kept as they are, and a header already set is
/// replaced, never duplicated.
pub fn with_cors(_response: MediaResponse) -> MediaResponse {
    todo!("add the CORS headers")
}

/// The answer to an `OPTIONS` preflight, produced without touching the NAS:
/// 204, `Access-Control-Allow-Origin: *`, `Access-Control-Allow-Methods:
/// GET, HEAD`, `Access-Control-Allow-Headers: Range` and
/// `Access-Control-Max-Age: 600`; empty body.
pub fn preflight_response() -> MediaResponse {
    todo!("answer a CORS preflight")
}
