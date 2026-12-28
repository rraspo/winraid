//! Navigation guards for every app webview (main window, What's New, tray
//! flyout), mirroring `electron/window-guards.js`. Renderer or NAS-sourced
//! content must never open new windows or navigate the app away from its own
//! page.

/// The answer to a `window.open()` / `target=_blank` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowOpenDecision {
    Deny,
}

/// Mirrors `createWindowOpenHandler()`: every new-window request is denied,
/// whatever the URL.
pub fn window_open_decision(url: &str) -> WindowOpenDecision {
    let _ = url;
    unimplemented!()
}

/// Why a guard could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidAppUrl(pub String);

/// Mirrors `createWillNavigateHandler(appUrl)`.
pub struct NavigationGuard {
    _state: (),
}

impl NavigationGuard {
    /// A guard for the app page at `app_url` (the dev server URL, or the
    /// packaged app's own URL). Fails when `app_url` is not an absolute URL.
    pub fn new(app_url: &str) -> Result<NavigationGuard, InvalidAppUrl> {
        let _ = app_url;
        unimplemented!()
    }

    /// Whether a top-level navigation to `url` may proceed: only when it
    /// stays on the app page, that is the same serialized origin AND the same
    /// path as the app URL (so a hash change such as `#whatsnew` is allowed).
    /// The path check matters because every `file:` URL serializes its origin
    /// as `"null"`: without it any local file would count as the app's own
    /// page. A URL that does not parse is refused, never a panic.
    pub fn allows(&self, url: &str) -> bool {
        let _ = url;
        unimplemented!()
    }
}
