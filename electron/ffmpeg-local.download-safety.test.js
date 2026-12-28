// The ffmpeg download runs code from the internet on the user's PC, so what
// it unpacks must be what the publisher shipped, and the path of the user's
// data folder must never become part of a PowerShell command line.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { EventEmitter } from 'events'
import { createHash } from 'crypto'
import { existsSync, mkdtempSync, mkdirSync, writeFileSync, rmSync, readdirSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'

const spawnMock = vi.fn()
vi.mock('child_process', () => {
  const spawn = (...args) => spawnMock(...args)
  return { spawn, default: { spawn } }
})

const { downloadFfmpeg } = await import('./ffmpeg-local.js')
const { FFMPEG_WIN64_CANDIDATES, FFMPEG_WIN64_SHA256 } = await import('./video-trim.js')

const ARCHIVE_BYTES = 1000
const ARCHIVE_SHA256 = createHash('sha256').update(Buffer.alloc(ARCHIVE_BYTES)).digest('hex')
const [CANDIDATE] = FFMPEG_WIN64_CANDIDATES
const CHAIN = ['https://mirror-a.test/ffmpeg.zip', 'https://mirror-b.test/ffmpeg.zip']

let dataDir

beforeEach(() => {
  // A folder name PowerShell would treat as code if it were interpolated
  // (a double quote is not allowed in a Windows folder name; a single quote is).
  dataDir = mkdtempSync(join(tmpdir(), "wr-$(boom)-'q'-"))
  spawnMock.mockReset()
})

afterEach(() => {
  rmSync(dataDir, { recursive: true, force: true })
})

function respondingRequest() {
  const req = new EventEmitter()
  req.end = vi.fn(() => {
    queueMicrotask(() => {
      const res = new EventEmitter()
      res.statusCode = 200
      res.headers = { 'content-length': String(ARCHIVE_BYTES) }
      req.emit('response', res)
      res.emit('data', Buffer.alloc(ARCHIVE_BYTES / 2))
      res.emit('data', Buffer.alloc(ARCHIVE_BYTES / 2))
      res.emit('end')
    })
  })
  req.abort = vi.fn()
  return req
}

function stubSpawn() {
  spawnMock.mockImplementation((command, args, options) => {
    const proc = new EventEmitter()
    proc.stdout = new EventEmitter()
    queueMicrotask(() => {
      if (String(command).includes('powershell')) {
        const destination = options?.env?.WINRAID_DESTINATION
        if (destination) {
          const binDir = join(destination, 'ffmpeg-build', 'bin')
          mkdirSync(binDir, { recursive: true })
          writeFileSync(join(binDir, 'ffmpeg.exe'), 'stub')
        }
        return proc.emit('close', 0)
      }
      proc.stdout.emit('data', 'ffmpeg version 8.1.2-static Copyright (c) ...')
      proc.emit('close', 0)
    })
    return proc
  })
}

describe('the pinned checksums', () => {
  it('pins a SHA-256 for the project mirror', () => {
    expect(FFMPEG_WIN64_SHA256[CANDIDATE]).toMatch(/^[0-9a-f]{64}$/)
  })
})

describe('extraction', () => {
  it('passes the archive and destination as environment values, never inside the command text', async () => {
    stubSpawn()
    const request = vi.fn(() => respondingRequest())

    const result = await downloadFfmpeg({
      dataDir, request, onProgress: vi.fn(), checksums: { [CANDIDATE]: ARCHIVE_SHA256 },
    })

    expect(result.ok).toBe(true)
    const extraction = spawnMock.mock.calls.find(([command]) => String(command).includes('powershell'))
    const [, args, options] = extraction
    expect(args.join(' ')).not.toContain(dataDir)
    expect(args.join(' ')).not.toContain('boom')
    expect(args.join(' ')).toContain('-LiteralPath')
    expect(options.env.WINRAID_ARCHIVE).toBe(join(dataDir, 'ffmpeg', 'download.zip'))
    expect(options.env.WINRAID_DESTINATION).toBe(join(dataDir, 'ffmpeg', 'extract'))
  })
})

describe('checksum verification', () => {
  it('refuses an archive whose SHA-256 differs from the pinned one and leaves nothing behind', async () => {
    stubSpawn()
    const request = vi.fn(() => respondingRequest())
    const wrongChecksum = 'f'.repeat(64)

    const result = await downloadFfmpeg({
      dataDir, request, onProgress: vi.fn(), checksums: { [CANDIDATE]: wrongChecksum },
    })

    expect(result.ok).toBe(false)
    expect(result.error).toMatch(/checksum/i)
    expect(spawnMock.mock.calls.some(([command]) => String(command).includes('powershell'))).toBe(false)
    expect(existsSync(join(dataDir, 'ffmpeg', 'ffmpeg.exe'))).toBe(false)
    expect(readdirSync(join(dataDir, 'ffmpeg'))).toEqual([])
  })

  it('does not download a candidate that has no pinned checksum', async () => {
    stubSpawn()
    const request = vi.fn(() => respondingRequest())

    const result = await downloadFfmpeg({ dataDir, request, onProgress: vi.fn(), checksums: {} })

    expect(result.ok).toBe(false)
    expect(request).not.toHaveBeenCalled()
    expect(result.error).toMatch(/no publisher checksum/i)
  })

  it('falls through to the next candidate when the first one fails verification', async () => {
    stubSpawn()
    const tried = []
    const request = vi.fn((url) => { tried.push(url); return respondingRequest() })

    const result = await downloadFfmpeg({
      dataDir, request, onProgress: vi.fn(),
      candidates: CHAIN,
      checksums: { [CHAIN[0]]: 'f'.repeat(64), [CHAIN[1]]: ARCHIVE_SHA256 },
    })

    expect(result.ok).toBe(true)
    expect(tried).toEqual([CHAIN[0], CHAIN[1]])
  })
})
