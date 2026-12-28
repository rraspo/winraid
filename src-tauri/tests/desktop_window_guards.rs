//! Acceptance tests for the navigation guards, mirroring
//! `electron/window-guards.test.js` case for case, plus the Tauri build's own
//! app origin and hostile schemes.

use winraid_lib::desktop::window_guards::{window_open_decision, NavigationGuard, WindowOpenDecision};

fn guard(app_url: &str) -> NavigationGuard {
    NavigationGuard::new(app_url).expect("valid app URL")
}

// ---------------------------------------------------------------------------
// window-guards.test.js: "createWindowOpenHandler"
// ---------------------------------------------------------------------------

// "returns a handler that always denies window-open"
#[test]
fn returns_a_handler_that_always_denies_window_open() {
    assert_eq!(window_open_decision("https://example.com"), WindowOpenDecision::Deny);
}

// "denies regardless of the requested URL"
#[test]
fn denies_regardless_of_the_requested_url() {
    assert_eq!(window_open_decision("nas-stream://conn/etc/passwd"), WindowOpenDecision::Deny);
    assert_eq!(window_open_decision("javascript:alert(1)"), WindowOpenDecision::Deny);
    assert_eq!(window_open_decision(""), WindowOpenDecision::Deny);
}

// ---------------------------------------------------------------------------
// window-guards.test.js: "createWillNavigateHandler — dev server origin"
// ---------------------------------------------------------------------------

const DEV_URL: &str = "http://localhost:5173/";

// "prevents navigation to a different origin"
#[test]
fn dev_prevents_navigation_to_a_different_origin() {
    assert!(!guard(DEV_URL).allows("https://evil.example.com/phish"));
}

// "prevents navigation to a different scheme entirely"
#[test]
fn dev_prevents_navigation_to_a_different_scheme_entirely() {
    assert!(!guard(DEV_URL).allows("file:///etc/passwd"));
}

// "allows navigation that only changes the hash (e.g. #whatsnew)"
#[test]
fn dev_allows_navigation_that_only_changes_the_hash() {
    assert!(guard(DEV_URL).allows("http://localhost:5173/#whatsnew"));
}

// "prevents navigation to a different path on the same origin"
#[test]
fn dev_prevents_navigation_to_a_different_path_on_the_same_origin() {
    assert!(!guard(DEV_URL).allows("http://localhost:5173/nested/path"));
}

// "prevents navigation on malformed URLs instead of throwing"
#[test]
fn dev_prevents_navigation_on_malformed_urls_instead_of_throwing() {
    assert!(!guard(DEV_URL).allows("not a url"));
    assert!(!guard(DEV_URL).allows(""));
}

#[test]
fn dev_prevents_navigation_to_another_port_on_the_same_host() {
    assert!(!guard(DEV_URL).allows("http://localhost:5174/"));
}

// ---------------------------------------------------------------------------
// window-guards.test.js: "createWillNavigateHandler — packaged file:// origin"
// ---------------------------------------------------------------------------

const FILE_URL: &str = "file:///app/out/renderer/index.html";

// "allows navigation that only changes the hash (e.g. #whatsnew)"
#[test]
fn file_allows_navigation_that_only_changes_the_hash() {
    // Every file: URL's origin serializes as "null": the guard must compare
    // that serialization (equal), not opaque origin identities (never equal).
    assert!(guard(FILE_URL).allows("file:///app/out/renderer/index.html#whatsnew"));
}

// "prevents navigation to a different local file"
#[test]
fn file_prevents_navigation_to_a_different_local_file() {
    assert!(!guard(FILE_URL).allows("file:///etc/passwd"));
}

// "prevents navigation to a remote origin"
#[test]
fn file_prevents_navigation_to_a_remote_origin() {
    assert!(!guard(FILE_URL).allows("https://evil.example.com/phish"));
}

#[test]
fn file_prevents_javascript_and_data_urls_whose_origin_is_also_null() {
    assert!(!guard(FILE_URL).allows("javascript:alert(1)"));
    assert!(!guard(FILE_URL).allows("data:text/html,<script>alert(1)</script>"));
}

// ---------------------------------------------------------------------------
// The Tauri build's app origin
// ---------------------------------------------------------------------------

const TAURI_URL: &str = "http://tauri.localhost/";

#[test]
fn tauri_allows_hash_routes_on_its_own_page() {
    assert!(guard(TAURI_URL).allows("http://tauri.localhost/#whatsnew"));
    assert!(guard(TAURI_URL).allows("http://tauri.localhost/#tray"));
}

#[test]
fn tauri_prevents_other_paths_schemes_and_hosts() {
    let tauri = guard(TAURI_URL);
    assert!(!tauri.allows("http://tauri.localhost/other"));
    assert!(!tauri.allows("https://tauri.localhost/"));
    assert!(!tauri.allows("http://tauri.localhost.evil.example.com/"));
    assert!(!tauri.allows("nas-stream://conn/etc/passwd"));
    assert!(!tauri.allows("javascript:alert(1)"));
}

#[test]
fn a_guard_cannot_be_built_from_a_relative_or_empty_app_url() {
    assert!(NavigationGuard::new("index.html").is_err());
    assert!(NavigationGuard::new("").is_err());
}
