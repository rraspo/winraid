// The nas-stream:// protocol handler: streams SFTP files to the renderer,
// serving thumbnails and full-size copies from an on-disk cache when it can
// prove the cache still matches the remote file. Everything that touches the
// app (the connection pool, nativeImage, the logger, the data folder) is
// injected, so the handler runs under test without Electron or a NAS.

import { createHash } from 'crypto'
import { extname, join } from 'path'
import {
  stat as statAsync, mkdir as mkdirAsync, writeFile as writeFileAsync,
  readFile as readFileAsync, access as accessAsync, unlink as unlinkAsync,
} from 'fs/promises'
import { validateRemotePath } from './validation.js'
import { decideCacheAction, stampCacheMtime } from './thumb-cache-freshness.js'

// Map of file extension -> MIME type used in Content-Type headers.
const MIME_BY_EXT = {
  // Images
  jpg:  'image/jpeg',
  jpeg: 'image/jpeg',
  png:  'image/png',
  gif:  'image/gif',
  webp: 'image/webp',
  svg:  'image/svg+xml',
  bmp:  'image/bmp',
  avif: 'image/avif',
  heic: 'image/heic',
  heif: 'image/heif',
  ico:  'image/x-icon',
  tif:  'image/tiff',
  tiff: 'image/tiff',
  // Video
  mp4:  'video/mp4',
  m4v:  'video/mp4',
  webm: 'video/webm',
  mov:  'video/quicktime',
  mkv:  'video/x-matroska',
  avi:  'video/x-msvideo',
  wmv:  'video/x-ms-wmv',
  flv:  'video/x-flv',
  mpg:  'video/mpeg',
  mpeg: 'video/mpeg',
  ogv:  'video/ogg',
  '3gp': 'video/3gpp',
  // Audio
  mp3:  'audio/mpeg',
  flac: 'audio/flac',
  wav:  'audio/wav',
  aac:  'audio/aac',
  ogg:  'audio/ogg',
  m4a:  'audio/mp4',
  opus: 'audio/ogg; codecs=opus',
  oga:  'audio/ogg',
  weba: 'audio/webm',
  wma:  'audio/x-ms-wma',
  aif:  'audio/aiff',
  aiff: 'audio/aiff',
  mka:  'audio/x-matroska',
  // Documents
  pdf:  'application/pdf',
  // Text / code
  txt:  'text/plain; charset=utf-8',
  json: 'application/json',
  xml:  'application/xml',
  md:   'text/plain; charset=utf-8',
  log:  'text/plain; charset=utf-8',
  csv:  'text/csv; charset=utf-8',
  yml:  'text/plain; charset=utf-8',
  yaml: 'text/plain; charset=utf-8',
  ini:  'text/plain; charset=utf-8',
  conf: 'text/plain; charset=utf-8',
  toml: 'text/plain; charset=utf-8',
}

export function mimeForPath(filePath) {
  const dot = filePath.lastIndexOf('.')
  if (dot === -1) return 'application/octet-stream'
  const ext = filePath.slice(dot + 1).toLowerCase()
  return MIME_BY_EXT[ext] ?? 'application/octet-stream'
}

// Decides a Range header against a file of fileSize bytes (RFC 9110 14.2):
//   { type: 'partial', start, end }  a satisfiable single range, end clamped
//   { type: 'unsatisfiable' }        a well-formed range that misses the file
//   { type: 'whole' }                no usable range: absent, another unit,
//                                    a syntax error or several ranges. A
//                                    server may ignore a Range it cannot
//                                    serve, and does.
export function parseRange(rangeHeader, fileSize) {
  const whole = { type: 'whole' }
  const header = typeof rangeHeader === 'string' ? rangeHeader.trim() : ''
  if (!header) return whole
  const match = header.match(/^bytes=(\d*)-(\d*)$/i)
  if (!match) return whole
  const [, first, last] = match
  if (!first && !last) return whole

  if (!first) {
    // Suffix range: the last N bytes.
    const suffixLength = Number(last)
    if (suffixLength === 0 || fileSize === 0) return { type: 'unsatisfiable' }
    return { type: 'partial', start: Math.max(0, fileSize - suffixLength), end: fileSize - 1 }
  }

  const start = Number(first)
  if (last && Number(last) < start) return whole
  if (start >= fileSize) return { type: 'unsatisfiable' }
  const end = last ? Math.min(Number(last), fileSize - 1) : fileSize - 1
  return { type: 'partial', start, end }
}

// The `v` query param carries the remote file's modified time (ms since
// epoch, matching the `modified` field from the directory listing) so the
// disk cache can prove it still matches the file it was made from. Missing
// or non-numeric means the caller can't state what it expects — treated as
// "no freshness signal" by decideCacheAction, never as a pass.
export function parseRequestedModified(url) {
  const raw = url.searchParams.get('v')
  // An empty or non-decimal value must not read as 0 (Number('') is 0).
  if (raw === null || !/^\d+(\.\d+)?$/.test(raw)) return null
  const parsed = Number(raw)
  return Number.isFinite(parsed) ? parsed : null
}

// Returns the absolute path where a thumbnail JPEG for remotePath should be
// stored under thumbsDir/{connId}/{sha256(remotePath)}.jpg
export function thumbCachePath(thumbsDir, connId, remotePath) {
  const hash = createHash('sha256').update(remotePath).digest('hex')
  return join(thumbsDir, connId, hash + '.jpg')
}

// Returns the absolute path for the full-resolution cached copy of remotePath,
// stored under thumbsDir/{connId}/full/{sha256(remotePath)}.{ext}
export function fullCachePath(thumbsDir, connId, remotePath) {
  const hash = createHash('sha256').update(remotePath).digest('hex')
  const ext  = extname(remotePath) || ''
  return join(thumbsDir, connId, 'full', hash + ext)
}

// Wraps a Node.js Readable into a Web ReadableStream safe for use in
// Electron protocol handlers. The `cancelled` flag prevents controller calls
// (enqueue / close / error) after Chromium cancels the request — calling any
// controller method on a cancelled stream throws a TypeError that crosses the
// JS/C++ boundary and causes a dangling raw_ptr crash in the renderer process.
export function nodeStreamToReadable(nodeStream) {
  let cancelled = false
  return new ReadableStream({
    start(controller) {
      nodeStream.on('data',  (chunk) => { if (!cancelled) controller.enqueue(chunk) })
      nodeStream.on('end',   ()      => { if (!cancelled) controller.close() })
      nodeStream.on('error', (err)   => { if (!cancelled) controller.error(err) })
    },
    cancel() { cancelled = true; nodeStream.destroy() },
  })
}

/**
 * Wraps a Node.js readable stream in a WHATWG ReadableStream, forwarding
 * chunks to the controller immediately (so the browser gets bytes as they
 * arrive), while simultaneously collecting chunks for a side-effect cache
 * write that fires after the stream ends.
 *
 * onCached(buf) is called once with the full buffer when the stream ends.
 * It is NOT called if the stream is cancelled or errors.
 */
export function nodeStreamToReadableWithCache(nodeStream, onCached) {
  let cancelled = false
  const chunks  = []
  return new ReadableStream({
    start(controller) {
      nodeStream.on('data', (chunk) => {
        if (cancelled) return
        chunks.push(chunk)
        controller.enqueue(chunk)
      })
      nodeStream.on('end', () => {
        if (cancelled) return
        controller.close()
        onCached(Buffer.concat(chunks))
      })
      nodeStream.on('error', (err) => {
        if (!cancelled) controller.error(err)
      })
    },
    cancel() {
      cancelled = true
      nodeStream.destroy()
    },
  })
}

// Stats a cache file for decideCacheAction's inputs. Any stat failure —
// the file is absent, or exists but couldn't be read — collapses to
// cachedMtime: null, which decideCacheAction always regenerates on; the
// ENOENT/other distinction only sharpens cacheExists for readability.
async function statCacheForFreshness(cachePath) {
  try {
    const { mtimeMs } = await statAsync(cachePath)
    return { cacheExists: true, cachedMtime: mtimeMs }
  } catch (err) {
    return { cacheExists: err?.code !== 'ENOENT', cachedMtime: null }
  }
}

// Thumbnail concurrency semaphore — cap simultaneous SFTP thumbnail downloads
// so the SSH connection isn't saturated by 20+ parallel reads when a large
// image folder is opened.
class Semaphore {
  constructor(n) { this._n = n; this._q = [] }
  acquire() {
    if (this._n > 0) { this._n--; return Promise.resolve() }
    return new Promise((r) => this._q.push(r))
  }
  release() { if (this._q.length > 0) this._q.shift()(); else this._n++ }
}

/**
 * @param {object} deps
 * @param {(connId: string) => Promise<object|null>} deps.poolGet
 * @param {(connId: string) => void} deps.poolTouch
 * @param {string} deps.thumbsDir — `<userData>/thumbs`
 * @param {(buf: Buffer) => Promise<Buffer|null>} deps.toThumbnailJpeg — null
 *   when the bytes cannot be rasterized
 * @param {(level: string, message: string) => void} deps.log
 * @returns {(request: Request) => Promise<Response>}
 */
export function createNasStreamServer({ poolGet, poolTouch, thumbsDir, toThumbnailJpeg, log }) {
  const thumbSem = new Semaphore(4)

  return async function serveNasStream(request) {
    try {
      const url = new URL(request.url)
      // hostname is the connectionId; pathname is the remote file path
      const connId     = url.hostname
      let remotePath
      try {
        remotePath = decodeURIComponent(url.pathname)
      } catch {
        return new Response('Bad Request', { status: 400 })
      }

      if (!connId || !validateRemotePath(remotePath)) {
        return new Response('Bad Request', { status: 400 })
      }

      // Renderer cancelled (e.g. the row scrolled out of the virtualized grid).
      // Bail before doing any SFTP work so we don't waste a thumbnail slot.
      if (request.signal?.aborted) return new Response(null, { status: 499 })

      const mime        = mimeForPath(remotePath)
      const rangeHeader = request.headers.get('range')
      const isThumb     = url.searchParams.get('thumb') === '1'
      const requestedModified = parseRequestedModified(url)
      const CACHE       = 'private, max-age=300'
      const thumbPath   = thumbCachePath(thumbsDir, connId, remotePath)
      const fullPath    = fullCachePath(thumbsDir, connId, remotePath)
      const wantsThumb  = isThumb && mime.startsWith('image/')

      // A fresh cache entry is served before the connection pool is touched,
      // so cached thumbnails and copies still show when the NAS is offline.
      // The entry is served only when its stamped mtime proves it still
      // matches the requested modified time; any uncertainty (unreadable
      // stat, no v= on the request) falls through to a fresh read rather than
      // risking stale bytes. ?bust=... discards the full-size copy first (used
      // after overwrite-saves like the crop feature).
      async function responseFromFreshCache() {
        if (!wantsThumb && url.searchParams.has('bust')) {
          await unlinkAsync(fullPath).catch(() => {})
        }
        const cachePath = wantsThumb ? thumbPath : fullPath
        const freshness = await statCacheForFreshness(cachePath)
        if (decideCacheAction({ ...freshness, requestedModified }) !== 'serve') return null
        const cached = await readFileAsync(cachePath).catch(() => null)
        if (!cached) return null
        const headers = wantsThumb
          ? { 'Content-Type': 'image/jpeg', 'Content-Length': String(cached.length), 'Cache-Control': CACHE }
          : {
              'Content-Type':   mime,
              'Content-Length': String(cached.length),
              'Accept-Ranges':  'bytes',
              'Cache-Control':  CACHE,
            }
        return new Response(cached, { status: 200, headers })
      }

      if (!rangeHeader) {
        const cachedResponse = await responseFromFreshCache()
        if (cachedResponse) return cachedResponse
      }

      const sftp = await poolGet(connId)
      if (!sftp) {
        return new Response('Connection not found or unavailable', { status: 404 })
      }
      poolTouch(connId)

      // Range request — stat first to validate bounds and build Content-Range.
      // A Range the server cannot use is ignored and the file served whole.
      if (rangeHeader) {
        const attrs = await statRemote(sftp, remotePath)
        if (!attrs) return new Response('File not found', { status: 404 })

        const fileSize = attrs.size ?? 0
        const range    = parseRange(rangeHeader, fileSize)
        if (range.type === 'unsatisfiable') {
          return new Response('Range Not Satisfiable', {
            status: 416,
            headers: { 'Content-Range': `bytes */${fileSize}` },
          })
        }
        if (range.type === 'partial') {
          const { start, end } = range
          const chunkSize = end - start + 1

          const stream = sftp.createReadStream(remotePath, { start, end })
          const body   = nodeStreamToReadable(stream)

          return new Response(body, {
            status: 206,
            headers: {
              'Content-Type':   mime,
              'Content-Length': String(chunkSize),
              'Content-Range':  `bytes ${start}-${end}/${fileSize}`,
              'Accept-Ranges':  'bytes',
              'Cache-Control':  CACHE,
            },
          })
        }
      }

      // A Range that was ignored is a whole-file request like any other.
      if (rangeHeader) {
        const cachedResponse = await responseFromFreshCache()
        if (cachedResponse) return cachedResponse
      }

      // No Range + image thumbnail — resize on a cache miss
      if (wantsThumb) {
        // Cache miss — limit to 4 concurrent SFTP thumbnail downloads so the
        // SSH connection isn't overwhelmed by large folders.
        await thumbSem.acquire()
        let buf
        try {
          // If the request was cancelled while queued (fast scroll), skip the
          // download so the freed slot goes to a thumbnail that's still on screen.
          if (request.signal?.aborted) return new Response(null, { status: 499 })

          const stream = sftp.createReadStream(remotePath)
          const chunks = []
          await new Promise((resolve, reject) => {
            const onAbort = () => { stream.destroy(); reject(new Error('aborted')) }
            request.signal?.addEventListener('abort', onAbort, { once: true })
            const cleanup = () => request.signal?.removeEventListener('abort', onAbort)
            stream.on('data',  (chunk) => chunks.push(chunk))
            stream.on('end',   () => { cleanup(); resolve() })
            stream.on('error', (e) => { cleanup(); reject(e) })
          })
          buf = Buffer.concat(chunks)
        } finally {
          thumbSem.release()
        }

        // Save full-res copy so QuickLook can serve it without re-fetching
        await mkdirAsync(join(thumbsDir, connId, 'full'), { recursive: true })
        await writeFileAsync(fullPath, buf).catch(() => {})
        if (requestedModified !== null) {
          try { stampCacheMtime(fullPath, requestedModified) } catch { /* best effort */ }
        }

        // nativeImage decode + resize runs in the next event-loop tick so IPC
        // and other work can interleave between thumbnail processing steps.
        const jpegBuf = await toThumbnailJpeg(buf)
        if (!jpegBuf) {
          // nativeImage could not rasterize this format (e.g. webp/svg) — serve
          // the original bytes as-is; the renderer's <img> handles them natively.
          log('info', `[thumb] nativeImage could not rasterize ${mime}, serving original — ${remotePath}`)
          return new Response(buf, {
            status: 200,
            headers: {
              'Content-Type':  mime,
              'Cache-Control': CACHE,
            },
          })
        }

        await mkdirAsync(join(thumbsDir, connId), { recursive: true })
        await writeFileAsync(thumbPath, jpegBuf).catch(() => {})
        if (requestedModified !== null) {
          try { stampCacheMtime(thumbPath, requestedModified) } catch { /* best effort */ }
        }

        return new Response(jpegBuf, {
          status: 200,
          headers: {
            'Content-Type':  'image/jpeg',
            'Cache-Control': CACHE,
          },
        })
      }

      // No Range + full file (full-res image or non-image). The size is
      // stated up front so the browser can show progress and a truncated
      // transfer is detectable.
      const attrs = await statRemote(sftp, remotePath)
      if (!attrs) return new Response('File not found', { status: 404 })

      const readStream = sftp.createReadStream(remotePath)

      // Video and audio are never buffered or cached: they are large, and the
      // media elements fetch them by Range anyway. A thumbnail request for one
      // is just the file itself.
      if (mime.startsWith('video/') || mime.startsWith('audio/')) {
        return new Response(nodeStreamToReadable(readStream), {
          status: 200,
          headers: {
            'Content-Type':   mime,
            'Content-Length': String(attrs.size ?? 0),
            'Accept-Ranges':  'bytes',
            'Cache-Control':  CACHE,
          },
        })
      }

      // Buffer from SFTP while streaming to the caller, then persist the
      // full-res copy and (if absent) the thumbnail.
      const body = nodeStreamToReadableWithCache(readStream, async (buf) => {
        try {
          await mkdirAsync(join(thumbsDir, connId, 'full'), { recursive: true })
          await writeFileAsync(fullPath, buf).catch(() => {})
          if (requestedModified !== null) {
            try { stampCacheMtime(fullPath, requestedModified) } catch { /* best effort */ }
          }

          // Populate thumbnail cache if this is an image and the thumb is missing
          if (mime.startsWith('image/')) {
            const hasThumb = await accessAsync(thumbPath).then(() => true).catch(() => false)
            if (!hasThumb) {
              const jpeg = await toThumbnailJpeg(buf)
              if (jpeg) {
                await mkdirAsync(join(thumbsDir, connId), { recursive: true })
                await writeFileAsync(thumbPath, jpeg).catch(() => {})
                if (requestedModified !== null) {
                  try { stampCacheMtime(thumbPath, requestedModified) } catch { /* best effort */ }
                }
              }
            }
          }
        } catch { /* cache write failure is non-fatal */ }
      })

      return new Response(body, {
        status: 200,
        headers: {
          'Content-Type':   mime,
          'Content-Length': String(attrs.size ?? 0),
          'Accept-Ranges':  'bytes',
          'Cache-Control':  CACHE,
        },
      })
    } catch (err) {
      // Cancelled requests (scrolled-past thumbnails) are expected — not errors.
      if (request.signal?.aborted || err?.message === 'aborted') {
        return new Response(null, { status: 499 })
      }
      log('error', `nas-stream error [${safeHost(request.url)}] ${safePath(request.url)} — ${err.message}`)
      return new Response('Internal Server Error', { status: 500 })
    }
  }
}

function statRemote(sftp, remotePath) {
  return new Promise((resolve, reject) =>
    sftp.stat(remotePath, (err, attrs) => (err ? reject(err) : resolve(attrs)))
  ).catch(() => null)
}

function safeHost(rawUrl) {
  try { return new URL(rawUrl).hostname } catch { return '?' }
}

function safePath(rawUrl) {
  try { return new URL(rawUrl).pathname } catch { return '?' }
}
