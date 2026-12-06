// nas-stream:// is a different origin from the renderer page (the dev server
// or file://). Without CORS, Chromium marks every image and video loaded from
// it as opaque: it still displays, but drawing it into a canvas taints the
// canvas (snapshots, crops, rotations and video stills cannot export) and
// fetch() from the page is refused (PDF preview). The scheme is therefore
// CORS-enabled and every response says any origin may read it; requests carry
// no credentials, so a wildcard is enough.

export const NAS_STREAM_PRIVILEGES = {
  standard:        true,
  supportFetchAPI: true,
  stream:          true,
  bypassCSP:       false,
  corsEnabled:     true,
}

const EXPOSED_HEADERS = 'Content-Range, Content-Length, Accept-Ranges, Content-Type'

export function withCors(response) {
  if (!response) return response
  response.headers.set('Access-Control-Allow-Origin', '*')
  response.headers.set('Access-Control-Expose-Headers', EXPOSED_HEADERS)
  return response
}

export function preflightResponse() {
  return new Response(null, {
    status: 204,
    headers: {
      'Access-Control-Allow-Origin':  '*',
      'Access-Control-Allow-Methods': 'GET, HEAD',
      'Access-Control-Allow-Headers': 'Range',
      'Access-Control-Max-Age':       '600',
    },
  })
}
