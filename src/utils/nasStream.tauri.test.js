// @vitest-environment node
import { describe, it, expect, afterEach, vi } from 'vitest'
import { readFileSync, readdirSync, statSync } from 'fs'
import { join, resolve, relative } from 'path'
import { nasStreamUrl } from './nasStream'

// Under WebView2 a custom protocol is served from http://<scheme>.localhost,
// so the connection id moves from the hostname into the first path segment:
//   Electron  nas-stream://<connectionId>/<path>?thumb=1&v=<ms>
//   Tauri     http://nas-stream.localhost/<connectionId>/<path>?thumb=1&v=<ms>
// The Tauri shell is recognised by window.__TAURI_INTERNALS__.

const root = resolve(import.meta.dirname, '../..')

function asTauri() {
  vi.stubGlobal('window', { __TAURI_INTERNALS__: {} })
}

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('nasStreamUrl under Tauri', () => {
  it('serves from the localhost origin with the connection as the first path segment', () => {
    asTauri()
    expect(nasStreamUrl('conn1', '/media/clip.mp4')).toBe('http://nas-stream.localhost/conn1/media/clip.mp4')
  })

  it.each(['/docs/a #1.pdf', '/docs/100%.pdf', '/docs/what?.pdf', '/docs/a&b=c.pdf', '/docs/ñandú ✓.mp4'])(
    'round-trips %s through URL parsing',
    (remotePath) => {
      asTauri()
      const url = new URL(nasStreamUrl('conn1', remotePath))
      expect(url.origin).toBe('http://nas-stream.localhost')
      const [, connectionId, ...rest] = url.pathname.split('/')
      expect(connectionId).toBe('conn1')
      expect(decodeURIComponent(`/${rest.join('/')}`)).toBe(remotePath)
      expect(url.hash).toBe('')
      expect(url.search).toBe('')
    },
  )

  it('encodes a connection id that is not URL-safe', () => {
    asTauri()
    expect(nasStreamUrl('my conn/1', '/a.mp4')).toBe('http://nas-stream.localhost/my%20conn%2F1/a.mp4')
  })

  it('adds the thumbnail, version and bust parameters in a fixed order', () => {
    asTauri()
    expect(nasStreamUrl('c1', '/a.jpg', { thumb: true, modified: 1760000000000 })).toBe(
      'http://nas-stream.localhost/c1/a.jpg?thumb=1&v=1760000000000',
    )
    expect(nasStreamUrl('c1', '/a.jpg', { modified: 5 })).toBe('http://nas-stream.localhost/c1/a.jpg?v=5')
    expect(nasStreamUrl('c1', '/a.jpg', { thumb: true })).toBe('http://nas-stream.localhost/c1/a.jpg?thumb=1')
    expect(nasStreamUrl('c1', '/a.jpg', { modified: 5, bust: 77 })).toBe('http://nas-stream.localhost/c1/a.jpg?v=5&bust=77')
  })

  it('leaves out parameters that are missing or zero', () => {
    asTauri()
    expect(nasStreamUrl('c1', '/a.jpg', { thumb: false, modified: 0, bust: undefined })).toBe('http://nas-stream.localhost/c1/a.jpg')
    expect(nasStreamUrl('c1', '/a.jpg', {})).toBe('http://nas-stream.localhost/c1/a.jpg')
    expect(nasStreamUrl('c1', '/a.jpg', null)).toBe('http://nas-stream.localhost/c1/a.jpg')
  })
})

describe('nasStreamUrl under Electron', () => {
  it('keeps the connection id as the hostname', () => {
    vi.stubGlobal('window', {})
    expect(nasStreamUrl('conn1', '/media/clip.mp4')).toBe('nas-stream://conn1/media/clip.mp4')
  })

  it('takes the same parameters', () => {
    vi.stubGlobal('window', {})
    expect(nasStreamUrl('c1', '/a.jpg', { thumb: true, modified: 9 })).toBe('nas-stream://c1/a.jpg?thumb=1&v=9')
    expect(nasStreamUrl('c1', '/a.jpg', { modified: 9, bust: 3 })).toBe('nas-stream://c1/a.jpg?v=9&bust=3')
  })

  it('works with no window at all (a plain node context)', () => {
    expect(nasStreamUrl('c1', '/a.jpg')).toBe('nas-stream://c1/a.jpg')
  })
})

function sourceFiles(directory) {
  return readdirSync(directory).flatMap((name) => {
    const path = join(directory, name)
    if (statSync(path).isDirectory()) return name === '__mocks__' ? [] : sourceFiles(path)
    return /\.(js|jsx)$/.test(name) && !/\.test\.(js|jsx)$/.test(name) ? [path] : []
  })
}

describe('who builds nas-stream URLs', () => {
  it('is nasStream.js alone, so the Tauri origin is decided in one place', () => {
    const offenders = sourceFiles(join(root, 'src'))
      .filter((path) => !path.endsWith(join('utils', 'nasStream.js')))
      .filter((path) => /['"`]nas-stream:\/\//.test(readFileSync(path, 'utf8')))
      .map((path) => relative(root, path))
    expect(offenders).toEqual([])
  })
})

describe('the Tauri content security policy', () => {
  it('lets the webview load media, images, frames, objects and fetches from the protocol origin', async () => {
    const { default: config } = await import('../../vite.tauri.config.js')
    const plugin = config.plugins.flat().find((candidate) => candidate?.name === 'winraid-tauri-csp')
    expect(plugin).toBeTruthy()
    const html = readFileSync(join(root, 'index.html'), 'utf8')
    const transformed = plugin.transformIndexHtml(html)
    const policy = /content="([^"]*)"/.exec(transformed.match(/<meta[^>]*Content-Security-Policy[\s\S]*?>/)[0])[1]
    for (const directive of ['img-src', 'media-src', 'frame-src', 'object-src', 'connect-src']) {
      const line = new RegExp(`${directive}\\s+([^;]*);`).exec(policy)?.[1] ?? ''
      expect(line, directive).toContain('http://nas-stream.localhost')
    }
    // The Electron scheme stays allowed and the ipc origins are still there.
    expect(policy).toContain('nas-stream:')
    expect(policy).toContain('http://ipc.localhost')
  })
})
