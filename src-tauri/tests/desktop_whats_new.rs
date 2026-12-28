//! Acceptance tests for What's New: parsing `src/whatsNew.json` (the file the
//! renderer and the release script read) and the show-once-per-version
//! decision. The Electron build has no automatic showing and no test for it;
//! the parity checks below hold the Rust types to the real file and to the
//! icon map in `src/views/WhatsNew.jsx`.

mod desktop_common;

use std::fs;

use serde_json::json;
use winraid_lib::desktop::whats_new::{
    parse_whats_new, whats_new_decision, Highlight, WhatsNew, WhatsNewDecision, WhatsNewError, WHATS_NEW_SEEN_KEY,
};

use desktop_common::repo_root;

fn real_whats_new_text() -> String {
    fs::read_to_string(repo_root().join("src").join("whatsNew.json")).expect("src/whatsNew.json readable")
}

fn notes(version: &str) -> Result<WhatsNew, WhatsNewError> {
    Ok(WhatsNew {
        version: version.into(),
        highlights: vec![Highlight { icon: "RefreshCw".into(), title: "T".into(), body: "B".into() }],
    })
}

// ---------------------------------------------------------------------------
// Parity with the shipped files (no stub involved)
// ---------------------------------------------------------------------------

#[test]
fn parity_the_shipped_whats_new_json_has_the_shape_the_rust_types_declare() {
    let parsed: WhatsNew = serde_json::from_str(&real_whats_new_text()).expect("whatsNew.json matches WhatsNew");
    assert!(!parsed.highlights.is_empty());
    let parts: Vec<&str> = parsed.version.split('.').collect();
    assert_eq!(parts.len(), 3, "version is MAJOR.MINOR.PATCH");
    assert!(parts.iter().all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())));
}

#[test]
fn parity_every_highlight_icon_is_mapped_by_the_whats_new_view() {
    let parsed: WhatsNew = serde_json::from_str(&real_whats_new_text()).unwrap();
    let view = fs::read_to_string(repo_root().join("src").join("views").join("WhatsNew.jsx")).unwrap();
    let icon_map = view.lines().find(|line| line.trim_start().starts_with("const ICONS")).expect("ICONS map in WhatsNew.jsx");
    for highlight in &parsed.highlights {
        assert!(icon_map.contains(&highlight.icon), "icon {} is not in the ICONS map", highlight.icon);
    }
}

// ---------------------------------------------------------------------------
// parse_whats_new
// ---------------------------------------------------------------------------

#[test]
fn the_shipped_file_parses() {
    let text = real_whats_new_text();
    let expected: WhatsNew = serde_json::from_str(&text).unwrap();
    assert_eq!(parse_whats_new(&text), Ok(expected));
}

#[test]
fn unknown_fields_are_ignored() {
    let parsed = parse_whats_new(r#"{"version":"1.2.3","extra":1,"highlights":[{"icon":"Crop","title":"t","body":"b","x":2}]}"#);
    assert_eq!(
        parsed,
        Ok(WhatsNew {
            version: "1.2.3".into(),
            highlights: vec![Highlight { icon: "Crop".into(), title: "t".into(), body: "b".into() }],
        })
    );
}

#[test]
fn text_that_is_not_json_is_malformed() {
    assert!(matches!(parse_whats_new("{ \"version\": "), Err(WhatsNewError::Malformed(_))));
    assert!(matches!(parse_whats_new(""), Err(WhatsNewError::Malformed(_))));
}

#[test]
fn a_missing_or_non_string_version_is_malformed() {
    assert!(matches!(
        parse_whats_new(r#"{"highlights":[{"icon":"Crop","title":"t","body":"b"}]}"#),
        Err(WhatsNewError::Malformed(_))
    ));
    assert!(matches!(
        parse_whats_new(r#"{"version":320,"highlights":[{"icon":"Crop","title":"t","body":"b"}]}"#),
        Err(WhatsNewError::Malformed(_))
    ));
}

#[test]
fn a_version_that_is_not_major_minor_patch_is_rejected() {
    for bad in ["v3.2.0", "3.2", "3.2.0-beta", "", "three"] {
        let text = json!({ "version": bad, "highlights": [{ "icon": "Crop", "title": "t", "body": "b" }] }).to_string();
        assert_eq!(parse_whats_new(&text), Err(WhatsNewError::BadVersion(bad.to_string())), "{bad:?}");
    }
}

#[test]
fn empty_highlights_are_rejected() {
    assert_eq!(parse_whats_new(r#"{"version":"1.0.0","highlights":[]}"#), Err(WhatsNewError::NoHighlights));
}

#[test]
fn a_highlight_missing_a_field_is_malformed() {
    assert!(matches!(
        parse_whats_new(r#"{"version":"1.0.0","highlights":[{"icon":"Crop","title":"t"}]}"#),
        Err(WhatsNewError::Malformed(_))
    ));
}

// ---------------------------------------------------------------------------
// Show once per version
// ---------------------------------------------------------------------------

#[test]
fn the_seen_version_lives_under_a_backend_only_config_key() {
    assert_eq!(WHATS_NEW_SEEN_KEY, "whatsNewSeenVersion");
    assert!(!winraid_lib::config::CONFIG_SET_ALLOWLIST.contains(&WHATS_NEW_SEEN_KEY));
}

#[test]
fn it_shows_when_nothing_was_recorded_yet() {
    assert_eq!(whats_new_decision("3.2.0", &notes("3.2.0"), None), WhatsNewDecision::Show);
    assert_eq!(whats_new_decision("3.2.0", &notes("3.2.0"), Some(&json!(null))), WhatsNewDecision::Show);
}

#[test]
fn it_shows_after_an_update_from_an_earlier_version() {
    assert_eq!(whats_new_decision("3.2.0", &notes("3.2.0"), Some(&json!("3.1.4"))), WhatsNewDecision::Show);
}

#[test]
fn it_does_not_show_twice_for_the_same_version() {
    assert_eq!(whats_new_decision("3.2.0", &notes("3.2.0"), Some(&json!("3.2.0"))), WhatsNewDecision::Skip);
}

#[test]
fn a_recorded_value_that_is_not_a_string_counts_as_not_seen() {
    for odd in [json!(320), json!(true), json!({ "version": "3.2.0" }), json!(["3.2.0"])] {
        assert_eq!(whats_new_decision("3.2.0", &notes("3.2.0"), Some(&odd)), WhatsNewDecision::Show, "{odd}");
    }
}

#[test]
fn highlights_written_for_another_version_are_never_shown() {
    assert_eq!(whats_new_decision("3.2.1", &notes("3.2.0"), None), WhatsNewDecision::Skip);
    assert_eq!(whats_new_decision("3.2.1", &notes("3.2.0"), Some(&json!("3.1.0"))), WhatsNewDecision::Skip);
}

#[test]
fn unusable_highlights_are_never_shown() {
    let broken: Result<WhatsNew, WhatsNewError> = Err(WhatsNewError::Malformed("bad".into()));
    assert_eq!(whats_new_decision("3.2.0", &broken, None), WhatsNewDecision::Skip);
    let bad_version: Result<WhatsNew, WhatsNewError> = Err(WhatsNewError::BadVersion("v3".into()));
    assert_eq!(whats_new_decision("3.2.0", &bad_version, Some(&json!("3.1.0"))), WhatsNewDecision::Skip);
}
