// The one place that builds URLs for the nas-stream protocol.
//
//   Electron  nas-stream://<connectionId>/<path>?thumb=1&v=<ms>&bust=<n>
//   Tauri     http://nas-stream.localhost/<connectionId>/<path>?thumb=1&v=<ms>&bust=<n>
//
// WebView2 serves a custom scheme from http://<scheme>.localhost, and a
// hostname cannot carry a case-sensitive connection id, so under Tauri the id
// is the first path segment. Query parameters: thumb (a 240 px JPEG), v (the
// file's modified time in ms, the cache freshness proof) and bust (discard the
// cached full copy). Missing or zero values are left out.
const TAURI_ORIGIN = 'http://nas-stream.localhost'

function isTauri() {
  return typeof window !== 'undefined' && Boolean(window.__TAURI_INTERNALS__)
}

export function nasStreamUrl(connectionId, remotePath, options) {
  const { thumb, modified, bust } = options ?? {}
  const encodedPath = remotePath.split('/').map(encodeURIComponent).join('/')
  const params = []
  if (thumb) params.push('thumb=1')
  if (modified) params.push(`v=${modified}`)
  if (bust) params.push(`bust=${bust}`)
  const query = params.length ? `?${params.join('&')}` : ''
  if (isTauri()) return `${TAURI_ORIGIN}/${encodeURIComponent(connectionId)}${encodedPath}${query}`
  return `nas-stream://${connectionId}${encodedPath}${query}`
}
