// @vitest-environment node
// SFTP backend transfer-path coverage: remote path construction
// (buildRemotePath), mkdirpRemote's tolerance for "already exists" SFTP
// error codes, and fastPut progress forwarding.
//
// Skip-if-exists integrity (the stat-based size comparison that decides
// whether to skip an upload) is already covered by the skip-integrity suite
// in sftp.verify.test.js — not repeated here.
import { describe, it, expect, vi, beforeEach } from 'vitest'

const state = vi.hoisted(() => ({
  statCalls: [],   // every remotePath passed to sftp.stat, in call order
  statImpl:  null, // (remotePath) => stats, or throws to simulate "not found"
  mkdirImpl: null, // (remotePath) => undefined, or throws to simulate an error
  fastPut:   null, // vi.fn per test, records upload attempts
  ended:     0,    // how many SSH connections were closed
  connects:  0,    // how many SSH connections were opened
  client:    null, // the last SSH client opened
  channel:   null, // the last SFTP channel opened
  channels:  0,    // how many SFTP channels were opened
  channelsEnded: 0, // how many SFTP channels were closed by the backend
}))

// The SSH layer pins host keys, and the pin store reads the app
// config, which imports electron. This backend runs in the transfer worker,
// where electron exists at runtime but not under vitest.
vi.mock('electron', () => ({
  app: { getPath: () => '/tmp/winraid-test' },
  safeStorage: { isEncryptionAvailable: () => false },
}))

vi.mock('ssh2', async () => {
  const { EventEmitter } = await import('events')
  class Client extends EventEmitter {
    connect() { state.connects++; state.client = this; setImmediate(() => this.emit('ready')) }
    sftp(callback) {
      // Shaped like ssh2's SFTP: an EventEmitter that emits 'end'/'close'
      // when the channel goes away.
      state.channel = Object.assign(new EventEmitter(), {
        stat: (remotePath, statCallback) => {
          state.statCalls.push(remotePath)
          try {
            statCallback(null, state.statImpl(remotePath))
          } catch (err) {
            statCallback(err)
          }
        },
        mkdir: (remotePath, mkdirCallback) => {
          try {
            state.mkdirImpl(remotePath)
            mkdirCallback(null)
          } catch (err) {
            mkdirCallback(err)
          }
        },
        fastPut: (...args) => state.fastPut(...args),
        end: () => { state.channelsEnded++ },
      })
      state.channels++
      callback(null, state.channel)
    }
    end() { state.ended++ }
  }
  return { Client }
})

vi.mock('fs/promises', () => ({
  readFile: vi.fn(() => Promise.resolve(Buffer.from('key'))),
  stat: vi.fn(() => Promise.resolve({
    size:    4096,
    atimeMs: 1_700_000_000_000,
    mtimeMs: 1_700_000_000_000,
  })),
}))
vi.mock('../sftp-helpers.js', () => ({ setSftpTimestamps: vi.fn(() => Promise.resolve()) }))
vi.mock('../logger.js', () => ({ log: vi.fn() }))

import { createSftpBackend } from './sftp.js'
import { createConnectionPool } from '../transfer/connection-pool.js'

// Each call gets its own pool, so no test inherits another's connection.
const freshPool = () => ({ pool: createConnectionPool(), key: 'conn-1' })

const CFG = { host: 'nas.local', port: 22, username: 'backup', password: 'x', remotePath: '/base' }

function notFoundError() {
  return Object.assign(new Error('No such file'), { code: 2 })
}

// buildRemotePath is an internal, unexported helper — it is exercised here
// through transfer(), by inspecting the remotePath argument of the first
// sftp.stat call, which is exactly buildRemotePath's return value.
describe('SFTP remote path construction (buildRemotePath, via transfer)', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    state.statCalls = []
    state.statImpl  = () => { throw notFoundError() } // remote never exists — proceed to upload
    state.mkdirImpl = () => {}                          // directories create cleanly
    state.fastPut   = vi.fn((localPath, remotePath, opts, done) => done(null))
  })

  it('normalizes backslashes to forward slashes when joining base and relPath', async () => {
    const job = { srcPath: 'C:\\watch\\f.mkv', filename: 'f.mkv', relPath: 'sub\\dir\\f.mkv', remoteDest: null }

    await createSftpBackend(CFG, freshPool()).transfer(job, vi.fn())

    expect(state.statCalls[0]).toBe('/base/sub/dir/f.mkv')
  })

  it('collapses duplicate slashes from a trailing base and a leading relPath', async () => {
    const cfgWithTrailingSlash = { ...CFG, remotePath: '/base//nested/' }
    const job = { srcPath: 'C:\\watch\\f.mkv', filename: 'f.mkv', relPath: '//extra//f.mkv', remoteDest: null }

    await createSftpBackend(cfgWithTrailingSlash, freshPool()).transfer(job, vi.fn())

    expect(state.statCalls[0]).toBe('/base/nested/extra/f.mkv')
  })
})

describe('SFTP mkdirpRemote — tolerates "already exists" SFTP error codes', () => {
  const job = { srcPath: 'C:\\watch\\f.mkv', filename: 'f.mkv', relPath: 'sub/f.mkv', remoteDest: null }

  beforeEach(() => {
    vi.clearAllMocks()
    state.statCalls = []
    state.statImpl  = () => { throw notFoundError() } // both the skip-check and every dir-check "miss"
    state.fastPut   = vi.fn((localPath, remotePath, opts, done) => done(null))
  })

  it.each([4, 11])('resolves without throwing when mkdir fails with code %i (dir already exists)', async (code) => {
    state.mkdirImpl = () => { throw Object.assign(new Error('Failure'), { code }) }

    await expect(createSftpBackend(CFG, freshPool()).transfer(job, vi.fn())).resolves.toEqual({})
    expect(state.fastPut).toHaveBeenCalledTimes(1)
  })

  it('rejects when mkdir fails with a genuine error code', async () => {
    state.mkdirImpl = () => { throw Object.assign(new Error('Permission denied'), { code: 2 }) }

    await expect(createSftpBackend(CFG, freshPool()).transfer(job, vi.fn())).rejects.toMatchObject({ code: 2 })
    expect(state.fastPut).not.toHaveBeenCalled()
  })
})

describe('SFTP fastPut progress forwarding', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    state.statCalls = []
    state.statImpl  = () => { throw notFoundError() }
    state.mkdirImpl = () => {}
  })

  it('forwards the fastPut step(transferred, _, total) callback to onProgress', async () => {
    state.fastPut = vi.fn((localPath, remotePath, opts, done) => {
      opts.step(2048, 256 * 1024, 8192) // (transferred, chunkSize, total) per ssh2's fastPut contract
      done(null)
    })
    const onProgress = vi.fn()
    const job = { srcPath: 'C:\\watch\\f.mkv', filename: 'f.mkv', relPath: 'f.mkv', remoteDest: null }

    await createSftpBackend(CFG, freshPool()).transfer(job, onProgress)

    expect(onProgress).toHaveBeenCalledWith(2048, 8192)
  })
})

describe('SFTP transfer — interruption', () => {
  beforeEach(() => {
    state.statCalls = []
    state.statImpl  = () => { throw new Error('No such file') }
    state.mkdirImpl = () => {}
    state.ended     = 0
    state.channelsEnded = 0
  })

  // Only the job's own channel: other jobs may be running over the same
  // connection.
  it('closes the job\'s SFTP channel and rejects with ABORT_ERR when the signal aborts mid-upload', async () => {
    let uploadStarted
    const started = new Promise((resolve) => { uploadStarted = resolve })
    state.fastPut = vi.fn(() => uploadStarted())   // never calls back, like a dead link
    const controller = new AbortController()

    const result = createSftpBackend(CFG, freshPool()).transfer(
      { srcPath: 'C:\\a.mkv', filename: 'a.mkv', relPath: 'a.mkv' }, () => {}, { signal: controller.signal })
    await started
    controller.abort()

    await expect(result).rejects.toMatchObject({ code: 'ABORT_ERR' })
    expect(state.channelsEnded).toBe(1)
    expect(state.ended).toBe(0)
  })
})

describe('SFTP transfer — the pooled connection', () => {
  const job = (name) => ({ srcPath: `C:\\watch\\${name}`, filename: name, relPath: name, remoteDest: null })

  beforeEach(() => {
    vi.clearAllMocks()
    state.statCalls = []
    state.statImpl  = () => { throw notFoundError() }
    state.mkdirImpl = () => {}
    state.fastPut   = vi.fn((localPath, remotePath, opts, done) => done(null))
    state.connects  = 0
    state.ended     = 0
    state.channels  = 0
  })

  it('runs consecutive jobs of a connection over one SSH connection and leaves it open', async () => {
    const backend = createSftpBackend(CFG, freshPool())

    await backend.transfer(job('a.mkv'), vi.fn())
    await backend.transfer(job('b.mkv'), vi.fn())
    await backend.transfer(job('c.mkv'), vi.fn())

    expect(state.connects).toBe(1)
    expect(state.ended).toBe(0)
    expect(state.fastPut).toHaveBeenCalledTimes(3)
  })

  it('keeps the connection after an SFTP status error (the server answered; the link is fine)', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    state.fastPut = vi.fn()
      .mockImplementationOnce((localPath, remotePath, opts, done) => done(Object.assign(new Error('Permission denied'), { code: 3 })))
      .mockImplementation((localPath, remotePath, opts, done) => done(null))

    await expect(backend.transfer(job('a.mkv'), vi.fn())).rejects.toMatchObject({ code: 3 })
    await backend.transfer(job('b.mkv'), vi.fn())

    expect(state.connects).toBe(1)
  })

  it('discards the connection after a transport error and opens a new one for the next job', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    state.fastPut = vi.fn()
      .mockImplementationOnce((localPath, remotePath, opts, done) => done(Object.assign(new Error('write EPIPE'), { code: 'EPIPE' })))
      .mockImplementation((localPath, remotePath, opts, done) => done(null))

    await expect(backend.transfer(job('a.mkv'), vi.fn())).rejects.toMatchObject({ code: 'EPIPE' })
    expect(state.ended).toBe(1)
    await backend.transfer(job('b.mkv'), vi.fn())

    expect(state.connects).toBe(2)
  })

  it('runs jobs at once over one SSH connection, each on its own SFTP channel', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    const finishes = []
    state.fastPut = vi.fn((localPath, remotePath, opts, done) => finishes.push(done))

    const running = ['a.mkv', 'b.mkv', 'c.mkv'].map((name) => backend.transfer(job(name), vi.fn()))
    await vi.waitFor(() => expect(finishes).toHaveLength(3))
    finishes.forEach((done) => done(null))
    await Promise.all(running)

    expect(state.connects).toBe(1)
    expect(state.channels).toBe(3)
  })

  it('probes a destination folder once per connection, not once per file', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    const folders = new Set(['/base', '/base/batch'])
    state.statImpl = (remotePath) => {
      if (folders.has(remotePath)) return { size: 0 }
      throw notFoundError()
    }

    for (const name of ['a.mkv', 'b.mkv', 'c.mkv']) {
      await backend.transfer({ ...job(name), relPath: `batch/${name}` }, vi.fn())
    }

    expect(state.statCalls.filter((path) => path === '/base/batch')).toHaveLength(1)
    expect(state.fastPut).toHaveBeenCalledTimes(3)
  })

  it('recreates a folder removed on the NAS since it was last seen, and uploads once more', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    const folders = new Set(['/base', '/base/batch'])
    state.statImpl = (remotePath) => {
      if (folders.has(remotePath)) return { size: 0 }
      throw notFoundError()
    }
    state.mkdirImpl = (remotePath) => { folders.add(remotePath) }
    await backend.transfer({ ...job('a.mkv'), relPath: 'batch/a.mkv' }, vi.fn())

    folders.delete('/base/batch')
    state.fastPut = vi.fn((localPath, remotePath, opts, done) => {
      done(folders.has('/base/batch') ? null : notFoundError())
    })
    await backend.transfer({ ...job('b.mkv'), relPath: 'batch/b.mkv' }, vi.fn())

    expect(folders.has('/base/batch')).toBe(true)
    expect(state.fastPut).toHaveBeenCalledTimes(2)
  })

  it('reports a missing folder it had just checked, without retrying', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    state.mkdirImpl = () => {}
    state.fastPut = vi.fn((localPath, remotePath, opts, done) => done(notFoundError()))

    await expect(backend.transfer({ ...job('a.mkv'), relPath: 'batch/a.mkv' }, vi.fn())).rejects.toMatchObject({ code: 2 })
    expect(state.fastPut).toHaveBeenCalledTimes(1)
  })

  it('gives the job after an aborted one a fresh channel on the same connection', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    let uploadStarted
    const started = new Promise((resolve) => { uploadStarted = resolve })
    state.fastPut = vi.fn()
      .mockImplementationOnce(() => uploadStarted())
      .mockImplementation((localPath, remotePath, opts, done) => done(null))
    const controller = new AbortController()

    const aborted = backend.transfer(job('a.mkv'), vi.fn(), { signal: controller.signal })
    await started
    controller.abort()
    await expect(aborted).rejects.toMatchObject({ code: 'ABORT_ERR' })
    await backend.transfer(job('b.mkv'), vi.fn())

    expect(state.connects).toBe(1)
    expect(state.channels).toBe(2)
  })

  it('opens a new connection when the connection settings changed', async () => {
    const connection = freshPool()

    await createSftpBackend(CFG, connection).transfer(job('a.mkv'), vi.fn())
    await createSftpBackend({ ...CFG, password: 'changed' }, connection).transfer(job('b.mkv'), vi.fn())

    expect(state.connects).toBe(2)
    expect(state.ended).toBe(1)
  })

  it('never shares a connection between two configured connections', async () => {
    const { pool } = freshPool()

    await createSftpBackend(CFG, { pool, key: 'conn-1' }).transfer(job('a.mkv'), vi.fn())
    await createSftpBackend(CFG, { pool, key: 'conn-2' }).transfer(job('b.mkv'), vi.fn())

    expect(state.connects).toBe(2)
  })
})

describe('SFTP transfer — the connection closing under a pending request', () => {
  const job = (name) => ({ srcPath: `C:\\watch\\${name}`, filename: name, relPath: name, remoteDest: null })

  beforeEach(() => {
    vi.clearAllMocks()
    state.statCalls = []
    state.statImpl  = () => { throw notFoundError() }
    state.mkdirImpl = () => {}
    state.connects  = 0
    state.ended     = 0
  })

  it('rejects with "Connection lost" when the SSH connection closes and the reply never comes', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    let uploadStarted
    const started = new Promise((resolve) => { uploadStarted = resolve })
    state.fastPut = vi.fn()
      .mockImplementationOnce(() => uploadStarted())   // never calls back
      .mockImplementation((localPath, remotePath, opts, done) => done(null))

    const pending = backend.transfer(job('a.mkv'), vi.fn())
    await started
    state.client.emit('close')

    await expect(pending).rejects.toThrow('Connection lost')
    await backend.transfer(job('b.mkv'), vi.fn())
    expect(state.connects).toBe(2)
  })

  it('rejects with "Connection lost", carrying the cause, when the SSH connection errors mid-request', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    let uploadStarted
    const started = new Promise((resolve) => { uploadStarted = resolve })
    state.fastPut = vi.fn(() => uploadStarted())   // never calls back

    const pending = backend.transfer(job('a.mkv'), vi.fn())
    await started
    state.client.emit('error', Object.assign(new Error('read ECONNRESET'), { code: 'ECONNRESET' }))

    await expect(pending).rejects.toThrow('Connection lost: read ECONNRESET')
  })

  it('releases the job when its SFTP channel ends on its own, and the next job gets a new connection', async () => {
    const backend = createSftpBackend(CFG, freshPool())
    let uploadStarted
    const started = new Promise((resolve) => { uploadStarted = resolve })
    state.fastPut = vi.fn()
      .mockImplementationOnce(() => uploadStarted())   // never calls back
      .mockImplementation((localPath, remotePath, opts, done) => done(null))
    const pending = backend.transfer(job('a.mkv'), vi.fn())
    await started

    state.channel.emit('end')
    await expect(pending).rejects.toThrow('Connection lost')
    await backend.transfer(job('b.mkv'), vi.fn())
    expect(state.connects).toBe(2)
  })
})
