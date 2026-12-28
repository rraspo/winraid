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
    let url = arg.and_then(Value::as_str).ok_or(ONLY_HTTP_ERROR)?;
    let has_prefix = |prefix: &str| url.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix));
    if has_prefix("http://") || has_prefix("https://") {
        Ok(url)
    } else {
        Err(ONLY_HTTP_ERROR)
    }
}

/// Mirrors `normalizeSystemAccent`: Windows reports the accent colour as
/// `RRGGBBAA`; the renderer deals only in opaque `#RRGGBB`. Returns `#` plus
/// the first six characters upper-cased, or `None` when `color` is missing
/// or shorter than six characters.
pub fn normalize_system_accent(color: Option<&str>) -> Option<String> {
    let color = color?;
    if color.chars().count() < 6 {
        return None;
    }
    let rgb: String = color.chars().take(6).collect();
    Some(format!("#{}", rgb.to_uppercase()))
}
