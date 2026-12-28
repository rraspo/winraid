//! What's New: the highlights in `src/whatsNew.json` (the same file the
//! renderer's What's New view and the release script read), and the
//! decision to open the What's New window by itself once per version.
//!
//! The Electron build only opens What's New from Settings; showing it once
//! after an update is new in this build. The version it was last shown for is
//! kept in `config.json` under [`WHATS_NEW_SEEN_KEY`], a key only the backend
//! writes (it is not in the renderer allowlist).

use serde::Deserialize;
use serde_json::Value;

/// Top-level config key holding the version What's New was last shown for.
pub const WHATS_NEW_SEEN_KEY: &str = "whatsNewSeenVersion";

/// One highlight: a Lucide icon name, a title and a one-line body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Highlight {
    pub icon: String,
    pub title: String,
    pub body: String,
}

/// The parsed `src/whatsNew.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WhatsNew {
    pub version: String,
    pub highlights: Vec<Highlight>,
}

/// Why `whatsNew.json` could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatsNewError {
    /// Not valid JSON, or a field missing or of the wrong type.
    Malformed(String),
    /// `version` is not `MAJOR.MINOR.PATCH` (digits only, no prefix).
    BadVersion(String),
    /// `highlights` is empty.
    NoHighlights,
}

/// Parses the text of `src/whatsNew.json`: an object with a string
/// `version` in `MAJOR.MINOR.PATCH` form and a non-empty `highlights` array
/// of `{ icon, title, body }` strings. Unknown fields are ignored.
pub fn parse_whats_new(text: &str) -> Result<WhatsNew, WhatsNewError> {
    let notes: WhatsNew = serde_json::from_str(text).map_err(|error| WhatsNewError::Malformed(error.to_string()))?;
    let parts: Vec<&str> = notes.version.split('.').collect();
    let semver = parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    if !semver {
        return Err(WhatsNewError::BadVersion(notes.version));
    }
    if notes.highlights.is_empty() {
        return Err(WhatsNewError::NoHighlights);
    }
    Ok(notes)
}

/// Whether to open What's New on launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhatsNewDecision {
    /// Open it, then record `app_version` under [`WHATS_NEW_SEEN_KEY`].
    Show,
    /// Do nothing.
    Skip,
}

/// Decides whether this launch opens What's New:
///
/// - `Skip` when the highlights are unusable (`notes` is an error) or were
///   written for another version than `app_version` (a release never shows
///   copy written for an earlier version).
/// - `Skip` when `seen` (the config value under [`WHATS_NEW_SEEN_KEY`]) is
///   the string `app_version`: it has been shown for this version already.
/// - `Show` otherwise: no value recorded yet (first run of this build,
///   including an upgrade from the Electron build, which never recorded
///   one), a different version, or a value that is not a string.
pub fn whats_new_decision(
    app_version: &str,
    notes: &Result<WhatsNew, WhatsNewError>,
    seen: Option<&Value>,
) -> WhatsNewDecision {
    let written_for_this_version = matches!(notes, Ok(notes) if notes.version == app_version);
    let already_seen = matches!(seen, Some(Value::String(version)) if version == app_version);
    if written_for_this_version && !already_seen {
        WhatsNewDecision::Show
    } else {
        WhatsNewDecision::Skip
    }
}
