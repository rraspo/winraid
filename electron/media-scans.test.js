// @vitest-environment node
// Cancelling a media scan: the renderer is told exactly once that the scan is
// over, and nothing the walk still holds reaches it afterwards.
import { describe, it, expect, vi, afterEach } from 'vitest'
import { mediaWalk } from './sftp-helpers.js'
import { createMediaScans } from './media-scans.js'

function fileItem(name) {
  return { filename: name, attrs: { mode: 0o100644, size: 100, mtime: 0 } }
}

afterEach(() => {
  vi.useRealTimers()
})

describe('mediaWalk after an abort', () => {
  it('does not flush its buffered batch', async () => {
    const controller = new AbortController()
    const files = Array.from({ length: 5 }, (_, index) => fileItem(`img${index}.jpg`))
    const sftp = {
      readdir: vi.fn((_path, callback) => {
        callback(null, files)
        // Abort between the readdir answer and the end of the walk.
        queueMicrotask(() => controller.abort())
      }),
    }
    const batches = []

    await mediaWalk(sftp, '/m', { signal: controller.signal, onBatch: (batch) => batches.push(batch) })

    // Only the immediate first emission may have gone out.
    expect(batches.flat().length).toBeLessThanOrEqual(1)
  })

  it('does not fire the flush timer after an abort', async () => {
    vi.useFakeTimers()
    const controller = new AbortController()
    const files = Array.from({ length: 5 }, (_, index) => fileItem(`img${index}.jpg`))
    const sftp = {
      readdir: vi.fn((_path, callback) => {
        callback(null, files)
        queueMicrotask(() => controller.abort())
      }),
    }
    const batches = []

    await mediaWalk(sftp, '/m', { signal: controller.signal, onBatch: (batch) => batches.push(batch) })
    const countAtAbort = batches.flat().length
    await vi.advanceTimersByTimeAsync(1000)

    expect(batches.flat().length).toBe(countAtAbort)
  })
})

function deferred() {
  let resolve
  let reject
  const promise = new Promise((resolvePromise, rejectPromise) => { resolve = resolvePromise; reject = rejectPromise })
  return { promise, resolve, reject }
}

function rig({ sftp = {} } = {}) {
  const sent = []
  const walks = []
  const walk = vi.fn((_sftp, _path, options) => {
    const gate = deferred()
    walks.push({ options, gate })
    return gate.promise
  })
  const scans = createMediaScans({
    walk,
    getSftp: vi.fn(async () => sftp),
    send: (channel, payload) => sent.push({ channel, payload }),
    log: vi.fn(),
  })
  const channels = (name) => sent.filter((entry) => entry.channel === name)
  return { scans, walks, sent, channels }
}

describe('createMediaScans', () => {
  it('reports found batches and one done when a scan finishes', async () => {
    const { scans, walks, channels } = rig()
    const started = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))
    walks[0].options.onBatch([{ path: '/m/a.jpg' }])
    walks[0].gate.resolve()

    expect(await started).toEqual({ ok: true })
    expect(channels('media:found')).toHaveLength(1)
    expect(channels('media:done')).toHaveLength(1)
    expect(channels('media:done')[0].payload.totalMatches).toBe(1)
  })

  it('emits media:done exactly once when a running scan is cancelled', async () => {
    const { scans, walks, channels } = rig()
    const started = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))

    scans.cancel('conn1')
    walks[0].gate.resolve()
    await started

    expect(channels('media:done')).toHaveLength(1)
  })

  it('forwards nothing from the walk once it is cancelled', async () => {
    const { scans, walks, channels } = rig()
    const started = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))

    scans.cancel('conn1')
    walks[0].options.onBatch([{ path: '/m/late.jpg' }])
    walks[0].options.onError({ path: '/m/x', code: 1, msg: 'late' })
    walks[0].gate.resolve()
    await started

    expect(channels('media:found')).toHaveLength(0)
    expect(channels('media:error')).toHaveLength(0)
  })

  it('does not start the walk when cancelled while the connection is being opened', async () => {
    const connection = deferred()
    const sent = []
    const walk = vi.fn(async () => {})
    const scans = createMediaScans({
      walk,
      getSftp: () => connection.promise,
      send: (channel, payload) => sent.push({ channel, payload }),
      log: vi.fn(),
    })

    const started = scans.start('conn1', '/m', {})
    scans.cancel('conn1')
    connection.resolve({})
    await started

    expect(walk).not.toHaveBeenCalled()
    expect(sent.filter((entry) => entry.channel === 'media:done')).toHaveLength(1)
  })

  it('does not emit a second done for a cancel after the scan finished', async () => {
    const { scans, walks, channels } = rig()
    const started = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))
    walks[0].gate.resolve()
    await started

    scans.cancel('conn1')

    expect(channels('media:done')).toHaveLength(1)
  })

  it('does not tell the renderer a scan it replaced is done', async () => {
    const { scans, walks, channels } = rig()
    const first = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))
    const second = scans.start('conn1', '/n', {})
    await vi.waitFor(() => expect(walks).toHaveLength(2))

    walks[0].gate.resolve()
    await first
    expect(channels('media:done')).toHaveLength(0)

    walks[1].gate.resolve()
    await second
    expect(channels('media:done')).toHaveLength(1)
  })

  it('answers a cancel for a connection with no scan', () => {
    const { scans } = rig()
    expect(scans.cancel('nobody')).toEqual({ ok: true })
  })

  it('reports a failed walk as an error and not as done', async () => {
    const { scans, walks, channels } = rig()
    const started = scans.start('conn1', '/m', {})
    await vi.waitFor(() => expect(walks).toHaveLength(1))
    walks[0].gate.reject(Object.assign(new Error('boom'), { code: 5 }))

    expect(await started).toEqual({ ok: false, error: 'boom' })
    expect(channels('media:error')).toHaveLength(1)
    expect(channels('media:done')).toHaveLength(0)
  })

  it('refuses a scan when there is no connection', async () => {
    const scans = createMediaScans({
      walk: vi.fn(), getSftp: async () => null, send: vi.fn(), log: vi.fn(),
    })
    expect(await scans.start('conn1', '/m', {})).toEqual({ ok: false, error: 'Connection unavailable' })
  })
})
