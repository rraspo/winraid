//! Whether a cached thumbnail or full-size copy still matches the remote file
//! it was made from (`electron/thumb-cache-freshness.js`). Any uncertainty
//! resolves to regenerating, never to serving.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

/// What the freshness check knows. Times are milliseconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheState {
    /// Does the cache file exist?
    pub cache_exists: bool,
    /// The cache file's mtime; `None` when it exists but could not be read.
    pub cached_mtime: Option<f64>,
    /// The `v` the request carries; `None` when it has none.
    pub requested_modified: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheAction {
    Serve,
    Regenerate,
}

/// `Serve` only when the file exists, its mtime is known, the request states
/// a modified time, and the two are equal. A cache that is newer than the
/// request is as stale as one that is older (a restore or clock skew).
pub fn decide_cache_action(state: CacheState) -> CacheAction {
    match state {
        CacheState { cache_exists: true, cached_mtime: Some(cached), requested_modified: Some(requested) }
            if cached == requested =>
        {
            CacheAction::Serve
        }
        _ => CacheAction::Regenerate,
    }
}

/// Stamps a written cache file's mtime with the remote file's modified time
/// (ms since the epoch, fractions kept as far as the filesystem allows), so a
/// later request for the same unchanged file is a `Serve`.
pub fn stamp_cache_mtime(cache_path: &Path, remote_modified_ms: f64) -> io::Result<()> {
    let whole_seconds = (remote_modified_ms / 1000.0).floor();
    if !whole_seconds.is_finite() || whole_seconds < 0.0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "modified time out of range"));
    }
    let nanos = ((remote_modified_ms - whole_seconds * 1000.0) * 1_000_000.0).round() as u32;
    let stamp = UNIX_EPOCH + Duration::new(whole_seconds as u64, nanos);
    OpenOptions::new().write(true).open(cache_path)?.set_modified(stamp)
}

/// The cache file's state for [`decide_cache_action`]: absent is
/// `cache_exists: false`; present gives its mtime in ms; present but not
/// readable (a stat failure other than not-found) is `cache_exists: true`
/// with no mtime.
pub fn cache_state_of(cache_path: &Path, requested_modified: Option<f64>) -> CacheState {
    match std::fs::metadata(cache_path) {
        Ok(metadata) => {
            let cached_mtime = metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .map(|since| since.as_secs() as f64 * 1000.0 + f64::from(since.subsec_nanos()) / 1_000_000.0);
            CacheState { cache_exists: true, cached_mtime, requested_modified }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            CacheState { cache_exists: false, cached_mtime: None, requested_modified }
        }
        Err(_) => CacheState { cache_exists: true, cached_mtime: None, requested_modified },
    }
}

/// The request's `v` query parameter: a finite number, else `None`. An absent
/// or empty value is `None` (an empty string is not 0), as is `v=abc`,
/// `v=NaN` and `v=Infinity`. Scientific notation parses (`1e12`). When `v`
/// appears twice the first wins.
pub fn parse_requested_modified(query: Option<&str>) -> Option<f64> {
    let value = query?
        .split('&')
        .find_map(|pair| pair.split_once('=').filter(|(name, _)| *name == "v").map(|(_, value)| value))?;
    value.trim().parse::<f64>().ok().filter(|number| number.is_finite())
}
