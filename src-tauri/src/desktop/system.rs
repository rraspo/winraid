//! Argument checks and value shaping for the `url:` and `system:` handlers in
//! `electron/main.js`. The Electron build has no `url:open`: the only `url:`
//! channel is `url:fetch`, and the renderer opens nothing externally.

use serde_json::Value;

/// The error `url:fetch` answers for a URL it refuses.
pub const ONLY_HTTP_ERROR: &str = "Only http(s) URLs are supported";

/// Mirrors the `url:fetch` guard (`/^https?:\/\//i`): the URL when the
/// argument is a string starting with `http://` or `https://` (scheme in any
/// case, nothing before it); otherwise `Err(ONLY_HTTP_ERROR)`. Refuses
/// `javascript:`, `file:`, `data:`, `ftp:` and every other scheme, as well as
/// non-string arguments.
pub fn fetchable_url(arg: Option<&Value>) -> Result<&str, &'static str> {
    let _ = arg;
    unimplemented!()
}

/// Mirrors `normalizeSystemAccent`: Windows reports the accent colour as
/// `RRGGBBAA`; the renderer deals only in opaque `#RRGGBB`. Returns `#` plus
/// the first six characters upper-cased, or `None` when `color` is missing
/// or shorter than six characters.
pub fn normalize_system_accent(color: Option<&str>) -> Option<String> {
    let _ = color;
    unimplemented!()
}
