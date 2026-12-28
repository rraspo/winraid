// @vitest-environment node
// The nas-stream:// handler against a fake SFTP session and a real cache
// folder. No Electron, no NAS: the pool, the logger and the thumbnail encoder
// are injected.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { Readable } from 'stream'
import { mkdtempSync, rmSync, existsSync, readdirSync, writeFileSync, mkdirSync, utimesSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'
import {
  createNasStreamServer, parseRange, parseRequestedModified, mimeForPath,
  thumbCachePath, fullCachePath,
} from './nas-stream.js'

const CONNECTION = 'conn1'

function fakeSftp(files) {
  const reads = []
  return {
    reads,
    stat(path, callback) {
      const content = files[path]
      if (!content) return callback(Object.assign(new Error('No such file'), { code: 2 }))
      callback(null, { size: content.length })
    },
    createReadStream(path, options = {}) {
      const content = files[path]
      reads.push({ path, ...options })
      const start = options.start ?? 0
      const end = options.end ?? content.length - 1
      return Readable.from([content.subarray(start, end + 1)])
    },
  }
}

let thumbsDir
let log

beforeEach(() => {
  thumbsDir = mkdtempSync(join(tmpdir(), 'wr-nas-stream-'))
  log = vi.fn()
})

afterEach(() => {
  rmSync(thumbsDir, { recursive: true, force: true })
})

function serverFor(sftp, { poolGet } = {}) {
  const getter = poolGet ?? vi.fn(async () => sftp)
  const serve = createNasStreamServer({
    poolGet: getter,
    poolTouch: vi.fn(),
    thumbsDir,
    toThumbnailJpeg: async () => Buffer.from('thumb-jpeg'),
    log,
  })
  return { serve, poolGet: getter }
}

function request(path, { range, query = '', method = 'GET' } = {}) {
  const headers = new Headers()
  if (range) headers.set('range', range)
  return { url: `nas-stream://${CONNECTION}${path}${query}`, method, headers, signal: undefined }
}

const ALPHABET = Buffer.from('abcdefghijklmnopqrstuvwxyz') // 26 bytes

describe('parseRange', () => {
  it('serves the last N bytes for a suffix range', () => {
    expect(parseRange('bytes=-5', 26)).toEqual({ type: 'partial', start: 21, end: 25 })
  })

  it('serves the whole file when the suffix is longer than the file', () => {
    expect(parseRange('bytes=-500', 26)).toEqual({ type: 'partial', start: 0, end: 25 })
  })

  it('clamps an end past the file to the last byte', () => {
    expect(parseRange('bytes=10-9999', 26)).toEqual({ type: 'partial', start: 10, end: 25 })
  })

  it('runs an open-ended range to the last byte', () => {
    expect(parseRange('bytes=20-', 26)).toEqual({ type: 'partial', start: 20, end: 25 })
  })

  it('is unsatisfiable when the start is past the file', () => {
    expect(parseRange('bytes=26-30', 26)).toEqual({ type: 'unsatisfiable' })
    expect(parseRange('bytes=-0', 26)).toEqual({ type: 'unsatisfiable' })
  })

  it.each(['bytes=abc', 'bytes=5-2', 'bytes=-', 'bytes=', 'items=0-5', 'bytes=0-1,5-6', 'garbage', ''])(
    'ignores %j and serves the whole file',
    (header) => {
      expect(parseRange(header, 26)).toEqual({ type: 'whole' })
    },
  )
})

describe('parseRequestedModified', () => {
  const urlWith = (query) => new URL(`nas-stream://conn1/a.png${query}`)

  it('reads a numeric v', () => {
    expect(parseRequestedModified(urlWith('?v=1700000000000'))).toBe(1700000000000)
  })

  it.each(['', '?v=', '?v=abc', '?v=%20', '?v=0x10', '?v=Infinity'])('treats %j as absent', (query) => {
    expect(parseRequestedModified(urlWith(query))).toBeNull()
  })
})

describe('mimeForPath', () => {
  it.each([
    ['/a/photo.avif', 'image/avif'],
    ['/a/photo.AVIF', 'image/avif'],
    ['/a/photo.heic', 'image/heic'],
    ['/a/icon.ico', 'image/x-icon'],
    ['/a/scan.tiff', 'image/tiff'],
    ['/a/clip.avi', 'video/x-msvideo'],
    ['/a/clip.ogv', 'video/ogg'],
    ['/a/song.wma', 'audio/x-ms-wma'],
    ['/a/notes.md', 'text/plain; charset=utf-8'],
    ['/a/photo.jpg', 'image/jpeg'],
    ['/a/unknown.zzz', 'application/octet-stream'],
  ])('%s is %s', (path, expected) => {
    expect(mimeForPath(path)).toBe(expected)
  })
})

describe('range requests', () => {
  it('answers a suffix range with the last bytes of the file', async () => {
    const { serve } = serverFor(fakeSftp({ '/m/a.mp4': ALPHABET }))
    const response = await serve(request('/m/a.mp4', { range: 'bytes=-5' }))
    expect(response.status).toBe(206)
    expect(response.headers.get('Content-Range')).toBe('bytes 21-25/26')
    expect(await response.text()).toBe('vwxyz')
  })

  it('shortens a range that runs past the end instead of refusing it', async () => {
    const { serve } = serverFor(fakeSftp({ '/m/a.mp4': ALPHABET }))
    const response = await serve(request('/m/a.mp4', { range: 'bytes=20-9999' }))
    expect(response.status).toBe(206)
    expect(response.headers.get('Content-Range')).toBe('bytes 20-25/26')
    expect(response.headers.get('Content-Length')).toBe('6')
    expect(await response.text()).toBe('uvwxyz')
  })

  it('answers 416 naming the size when the range misses the file', async () => {
    const { serve } = serverFor(fakeSftp({ '/m/a.mp4': ALPHABET }))
    const response = await serve(request('/m/a.mp4', { range: 'bytes=40-50' }))
    expect(response.status).toBe(416)
    expect(response.headers.get('Content-Range')).toBe('bytes */26')
  })

  it.each(['bytes=abc', 'bytes=0-1,5-6'])('serves the whole file for the unusable header %j', async (header) => {
    const { serve } = serverFor(fakeSftp({ '/m/a.mp4': ALPHABET }))
    const response = await serve(request('/m/a.mp4', { range: header }))
    expect(response.status).toBe(200)
    expect(await response.text()).toBe(ALPHABET.toString())
  })

  it('answers 404 for a range on a missing file', async () => {
    const { serve } = serverFor(fakeSftp({}))
    const response = await serve(request('/m/gone.mp4', { range: 'bytes=0-5' }))
    expect(response.status).toBe(404)
  })
})

describe('the modified-time stamp', () => {
  it('does not accept an empty v as a modified time of zero', async () => {
    const thumbPath = thumbCachePath(thumbsDir, CONNECTION, '/m/a.png')
    mkdirSync(join(thumbsDir, CONNECTION), { recursive: true })
    writeFileSync(thumbPath, 'stale-thumb')
    utimesSync(thumbPath, new Date(0), new Date(0))

    const { serve, poolGet } = serverFor(fakeSftp({ '/m/a.png': Buffer.from('png-bytes') }))
    const response = await serve(request('/m/a.png', { query: '?thumb=1&v=' }))

    expect(poolGet).toHaveBeenCalled()
    expect(await response.text()).not.toBe('stale-thumb')
  })
})

describe('a malformed request', () => {
  it('answers 400 for a broken percent escape instead of 500', async () => {
    const { serve } = serverFor(fakeSftp({}))
    const response = await serve(request('/m/100%.png'))
    expect(response.status).toBe(400)
    expect(log).not.toHaveBeenCalledWith('error', expect.anything())
  })
})

describe('a thumbnail request for a video', () => {
  it('streams the file without buffering it into the cache', async () => {
    const sftp = fakeSftp({ '/m/clip.mp4': ALPHABET })
    const { serve } = serverFor(sftp)

    const response = await serve(request('/m/clip.mp4', { query: '?thumb=1&v=5' }))
    expect(response.status).toBe(200)
    expect(await response.text()).toBe(ALPHABET.toString())
    await new Promise((resolve) => setTimeout(resolve, 50))

    expect(existsSync(fullCachePath(thumbsDir, CONNECTION, '/m/clip.mp4'))).toBe(false)
    expect(existsSync(thumbCachePath(thumbsDir, CONNECTION, '/m/clip.mp4'))).toBe(false)
    expect(existsSync(join(thumbsDir, CONNECTION)) ? readdirSync(join(thumbsDir, CONNECTION)) : []).toEqual([])
  })
})

describe('a whole-file response on a cache miss', () => {
  it('states its Content-Length', async () => {
    const { serve } = serverFor(fakeSftp({ '/m/a.png': Buffer.from('png-bytes') }))
    const response = await serve(request('/m/a.png'))
    expect(response.status).toBe(200)
    expect(response.headers.get('Content-Length')).toBe(String('png-bytes'.length))
    expect(await response.text()).toBe('png-bytes')
  })

  it('answers 404 when the file is missing', async () => {
    const { serve } = serverFor(fakeSftp({}))
    const response = await serve(request('/m/gone.png'))
    expect(response.status).toBe(404)
  })
})

describe('the cache before the connection', () => {
  it('serves a fresh cached thumbnail with no connection at all', async () => {
    const thumbPath = thumbCachePath(thumbsDir, CONNECTION, '/m/a.png')
    mkdirSync(join(thumbsDir, CONNECTION), { recursive: true })
    writeFileSync(thumbPath, 'cached-thumb')
    utimesSync(thumbPath, new Date(1_700_000_000_000), new Date(1_700_000_000_000))

    const { serve, poolGet } = serverFor(null, { poolGet: vi.fn(async () => null) })
    const response = await serve(request('/m/a.png', { query: '?thumb=1&v=1700000000000' }))

    expect(poolGet).not.toHaveBeenCalled()
    expect(response.status).toBe(200)
    expect(response.headers.get('Content-Type')).toBe('image/jpeg')
    expect(await response.text()).toBe('cached-thumb')
  })

  it('serves a fresh cached full-size copy with no connection at all', async () => {
    const fullPath = fullCachePath(thumbsDir, CONNECTION, '/m/a.png')
    mkdirSync(join(thumbsDir, CONNECTION, 'full'), { recursive: true })
    writeFileSync(fullPath, 'cached-full')
    utimesSync(fullPath, new Date(1_700_000_000_000), new Date(1_700_000_000_000))

    const { serve, poolGet } = serverFor(null, { poolGet: vi.fn(async () => null) })
    const response = await serve(request('/m/a.png', { query: '?v=1700000000000' }))

    expect(poolGet).not.toHaveBeenCalled()
    expect(await response.text()).toBe('cached-full')
  })

  it('still answers 404 offline when the cache is stale', async () => {
    const thumbPath = thumbCachePath(thumbsDir, CONNECTION, '/m/a.png')
    mkdirSync(join(thumbsDir, CONNECTION), { recursive: true })
    writeFileSync(thumbPath, 'cached-thumb')
    utimesSync(thumbPath, new Date(1_700_000_000_000), new Date(1_700_000_000_000))

    const { serve } = serverFor(null, { poolGet: vi.fn(async () => null) })
    const response = await serve(request('/m/a.png', { query: '?thumb=1&v=1800000000000' }))
    expect(response.status).toBe(404)
  })
})

describe('a thumbnail cache miss', () => {
  it('downloads the image, serves the JPEG and stamps both cache files', async () => {
    const { serve } = serverFor(fakeSftp({ '/m/a.png': Buffer.from('png-bytes') }))
    const response = await serve(request('/m/a.png', { query: '?thumb=1&v=1700000000000' }))

    expect(response.status).toBe(200)
    expect(response.headers.get('Content-Type')).toBe('image/jpeg')
    expect(await response.text()).toBe('thumb-jpeg')
    expect(existsSync(thumbCachePath(thumbsDir, CONNECTION, '/m/a.png'))).toBe(true)
    expect(existsSync(fullCachePath(thumbsDir, CONNECTION, '/m/a.png'))).toBe(true)
  })
})
