//! Acceptance tests for the `url:fetch` guard and the system accent colour
//! (the `url:` and `system:` handlers in `electron/main.js`), plus a parity
//! check that the renderer's bridge still names the commands and events this
//! port answers. The Electron build has no `url:open`.

mod desktop_common;

use std::fs;

use serde_json::{json, Value};
use winraid_lib::desktop::system::{fetchable_url, normalize_system_accent, ONLY_HTTP_ERROR};

use desktop_common::repo_root;

// ---------------------------------------------------------------------------
// url:fetch
// ---------------------------------------------------------------------------

#[test]
fn http_and_https_urls_are_fetchable_in_any_case() {
    for url in ["http://example.com/a.jpg", "https://example.com/v.mp4", "HTTPS://EXAMPLE.COM/", "Http://example.com"] {
        assert_eq!(fetchable_url(Some(&json!(url))), Ok(url), "{url}");
    }
}

#[test]
fn the_refusal_message_matches_the_electron_build() {
    assert_eq!(ONLY_HTTP_ERROR, "Only http(s) URLs are supported");
}

#[test]
fn javascript_file_and_data_urls_are_refused() {
    for url in [
        "javascript:alert(1)",
        "file:///C:/Windows/win.ini",
        "file://server/share/x",
        "data:text/html,<script>alert(1)</script>",
        "nas-stream://conn/etc/passwd",
        "ftp://example.com/x",
    ] {
        assert_eq!(fetchable_url(Some(&json!(url))), Err(ONLY_HTTP_ERROR), "{url}");
    }
}

#[test]
fn near_misses_of_the_http_prefix_are_refused() {
    for url in ["https:/example.com", "https:example.com", " https://example.com", "xhttps://example.com", "http//x", ""] {
        assert_eq!(fetchable_url(Some(&json!(url))), Err(ONLY_HTTP_ERROR), "{url:?}");
    }
}

#[test]
fn a_non_string_argument_is_refused() {
    for arg in [json!(null), json!(5), json!(["https://example.com"]), json!({ "url": "https://example.com" })] {
        assert_eq!(fetchable_url(Some(&arg)), Err(ONLY_HTTP_ERROR), "{arg}");
    }
    assert_eq!(fetchable_url(None), Err(ONLY_HTTP_ERROR));
}

// ---------------------------------------------------------------------------
// system:accent-color
// ---------------------------------------------------------------------------

#[test]
fn the_windows_accent_drops_its_alpha_and_is_upper_cased() {
    assert_eq!(normalize_system_accent(Some("0078d4ff")), Some("#0078D4".to_string()));
    assert_eq!(normalize_system_accent(Some("E81123FF")), Some("#E81123".to_string()));
}

#[test]
fn a_six_character_accent_is_kept_whole() {
    assert_eq!(normalize_system_accent(Some("00cc6a")), Some("#00CC6A".to_string()));
}

#[test]
fn a_missing_or_short_accent_reads_as_none() {
    assert_eq!(normalize_system_accent(None), None);
    assert_eq!(normalize_system_accent(Some("")), None);
    assert_eq!(normalize_system_accent(Some("abc12")), None);
}

// ---------------------------------------------------------------------------
// Parity with the renderer bridge (no stub involved)
// ---------------------------------------------------------------------------

#[test]
fn parity_the_preload_manifest_names_every_command_and_event_this_port_answers() {
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("src").join("platform").join("preloadManifest.json")).unwrap(),
    )
    .unwrap();
    let entries = manifest.as_array().expect("manifest is a list");
    let has = |kind: &str, channel: &str, command: Option<&str>| {
        entries.iter().any(|entry| {
            entry["kind"] == kind
                && entry["channel"] == channel
                && match command {
                    None => true,
                    Some(name) => entry["command"] == name,
                }
        })
    };

    for (channel, command) in [
        ("app:version", "app_version"),
        ("window:minimize", "window_minimize"),
        ("window:toggle-maximize", "window_toggle_maximize"),
        ("window:close", "window_close"),
        ("window:is-maximized", "window_is_maximized"),
        ("system:accent-color", "system_accent_color"),
        ("url:fetch", "url_fetch"),
        ("log:get-path", "log_get_path"),
        ("log:tail", "log_tail"),
        ("log:reveal", "log_reveal"),
        ("log:clear", "log_clear"),
        ("log:write", "log_write"),
        ("activity:tail", "activity_tail"),
        ("activity:clear", "activity_clear"),
        ("activity:reveal", "activity_reveal"),
        ("whatsnew:open", "whatsnew_open"),
        ("whatsnew:close", "whatsnew_close"),
        ("tray:open-flyout", "tray_open_flyout"),
        ("tray:show-main", "tray_show_main"),
        ("tray:quit", "tray_quit"),
        ("tray:open-connection", "tray_open_connection"),
    ] {
        assert!(has("invoke", channel, Some(command)), "invoke {channel} -> {command}");
    }

    for channel in [
        "window:maximized-changed",
        "system:accent-color-changed",
        "log:entry",
        "activity:entry",
        "tray:opened",
        "tray:open-connection",
    ] {
        assert!(has("on", channel, None), "event {channel}");
    }
}
