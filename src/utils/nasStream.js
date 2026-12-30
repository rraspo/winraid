// The one place that builds URLs for the nas-stream protocol.
//
//   http://nas-stream.localhost/<connectionId>/<path>?thumb=1&v=<ms>&bust=<n>
//
// WebView2 serves a custom scheme from http://<scheme>.localhost, and a
// hostname cannot carry a case-sensitive connection id, so the id is the
// first path segment. Query parameters: thumb (a 240 px JPEG), v (the
// file's modified time in ms, the cache freshness proof) and bust (discard the
// cached full copy). Missing or zero values are left out.
const STREAM_ORIGIN = 'http://nas-stream.localhost'

export function nasStreamUrl(connectionId, remotePath, options) {
  const { thumb, modified, bust } = options ?? {}
  const encodedPath = remotePath.split('/').map(encodeURIComponent).join('/')
  const params = []
  if (thumb) params.push('thumb=1')
  if (modified) params.push(`v=${modified}`)
  if (bust) params.push(`bust=${bust}`)
  const query = params.length ? `?${params.join('&')}` : ''
  return `${STREAM_ORIGIN}/${encodeURIComponent(connectionId)}${encodedPath}${query}`
}
