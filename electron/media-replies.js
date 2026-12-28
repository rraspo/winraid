// Replies the Electron build gives to the media channels that only the Tauri
// build implements. The renderer calls them on every build, so each one
// answers with a value it already knows how to treat as "nothing to say":
// Chromium inside Electron plays what the webview cannot, so there is no
// verdict to give.

/** `remote:media-playability`: no verdict, the player's own error is enough. */
export function electronPlayabilityReply() {
  return { ok: true, status: 'unknown' }
}
