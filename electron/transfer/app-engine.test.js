// @vitest-environment node
//
// The renderer listens on queue:updated and transfer:progress; this pins the
// payloads the engine's events are forwarded as.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

const { transferMock } = vi.hoisted(() => ({ transferMock: vi.fn() }))

vi.mock('../queue.js', () => ({
  getNextPending: vi.fn(), onPending: vi.fn(() => () => {}), updateJob: vi.fn(), listJobs: vi.fn(() => []), removeJob: vi.fn(),
  STATUS: { PENDING: 'PENDING', TRANSFERRING: 'TRANSFERRING', DONE: 'DONE', ERROR: 'ERROR' },
}))
vi.mock('../config.js', () => ({ getConfig: vi.fn() }))
vi.mock('../ipc-bridge.js', () => ({ init: vi.fn(), sendToRenderer: vi.fn(), notify: vi.fn() }))
vi.mock('../logger.js', () => ({ log: vi.fn() }))
vi.mock('../activity.js', () => ({ pushActivity: vi.fn() }))
vi.mock('../folder-mode.js', () => ({
  shouldPruneEmptyDirs: vi.fn(() => false),
  deletesLocalAfterUpload: vi.fn(() => false),
}))
vi.mock('../backends/sftp.js', () => ({
  createSftpBackend: vi.fn(() => ({ transfer: transferMock })),
}))

import { getNextPending, listJobs, removeJob, updateJob } from '../queue.js'
import { getConfig } from '../config.js'
import { sendToRenderer } from '../ipc-bridge.js'
import { createAppTransferEngine } from './app-engine.js'

const JOB = { id: 'job-1', srcPath: 'C:\\watch\\a.txt', filename: 'a.txt', relPath: 'a.txt', connectionId: 'conn-1' }

describe('transfer engine events reach the renderer', () => {
  let transfer

  beforeEach(() => {
    vi.useFakeTimers()
    transfer = createAppTransferEngine()
    getConfig.mockReturnValue({ connections: [{ id: 'conn-1', type: 'sftp', name: 'NAS', sftp: { remotePath: '/b' } }] })
  })

  afterEach(() => {
    transfer.stop()
    vi.useRealTimers()
    vi.clearAllMocks()
  })

  it('sends started, progress and done on the channels the renderer listens to', async () => {
    getNextPending.mockReturnValueOnce({ ...JOB }).mockReturnValue(null)
    let finish
    transferMock.mockImplementation((_job, onProgress) => new Promise((resolve) => {
      finish = () => { onProgress(100, 100); resolve({}) }
      onProgress(50, 100)
    }))
    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)
    expect(sendToRenderer).toHaveBeenCalledWith('queue:updated', { type: 'updated', job: { ...JOB, status: 'TRANSFERRING', progress: 0 } })
    expect(sendToRenderer).toHaveBeenCalledWith('transfer:progress', { jobId: 'job-1', percent: 50, bytesTransferred: 50, totalBytes: 100 })

    finish()
    await vi.advanceTimersByTimeAsync(1000)
    expect(sendToRenderer).toHaveBeenCalledWith('queue:updated', { type: 'updated', job: { ...JOB, status: 'DONE', progress: 1 } })
  })

  it('coalesces a burst of job changes into a few messages, each job\'s latest state only', async () => {
    const jobs = Array.from({ length: 200 }, (_unused, index) => ({ ...JOB, id: `job-${index}`, filename: `${index}.txt`, relPath: `${index}.txt` }))
    const handed = new Set()
    getNextPending.mockImplementation((accept) => {
      const next = jobs.find((candidate) => !handed.has(candidate.id) && accept(candidate))
      if (next) handed.add(next.id)
      return next ?? null
    })
    transferMock.mockImplementation(async (_job, onProgress) => { onProgress(100, 100); return {} })
    // One at a time: what is under test is the coalescing, and under fake
    // timers vitest's lazy-import shim can stall jobs that start together.
    getConfig.mockReturnValue({
      transferConcurrency: 1,
      connections: [{ id: 'conn-1', type: 'sftp', name: 'NAS', sftp: { remotePath: '/b' } }],
    })
    transfer.start()
    await vi.advanceTimersByTimeAsync(2000)

    const updates = sendToRenderer.mock.calls.filter(([channel]) => channel === 'queue:updated')
    const finalStates = new Map(updates.map(([, payload]) => [payload.job.id, payload.job.status]))
    expect(finalStates.size).toBe(200)
    expect([...finalStates.values()].every((status) => status === 'DONE')).toBe(true)
    // 200 jobs x (started + done) unthrottled; the first few start before the
    // first interval ends, every later state is the job's last.
    expect(updates.length).toBeLessThan(220)
  })

  it('sends a requeued job back as PENDING after a network failure', async () => {
    getNextPending.mockReturnValueOnce({ ...JOB }).mockReturnValue(null)
    transferMock.mockRejectedValue(Object.assign(new Error('reset'), { code: 'ECONNRESET' }))
    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)

    expect(sendToRenderer).toHaveBeenCalledWith('queue:updated', { type: 'updated', job: { ...JOB, status: 'PENDING', progress: 0 } })
  })

  it('cancelling a pending job removes it from the queue and tells the renderer', () => {
    listJobs.mockReturnValue([{ ...JOB, status: 'PENDING' }])

    expect(transfer.cancel('job-1')).toEqual({ ok: true })
    expect(updateJob).toHaveBeenCalledWith('job-1', { status: 'ERROR', errorMsg: 'Cancelled' })
    expect(removeJob).toHaveBeenCalledWith('job-1')
    expect(sendToRenderer).toHaveBeenCalledWith('queue:updated', { type: 'removed', jobId: 'job-1' })
  })

  it('cancelling a running job marks it ERROR "Cancelled" and tells the renderer', () => {
    listJobs.mockReturnValue([{ ...JOB, status: 'TRANSFERRING' }])

    expect(transfer.cancel('job-1')).toEqual({ ok: true })
    expect(removeJob).not.toHaveBeenCalled()
    expect(sendToRenderer).toHaveBeenCalledWith('queue:updated', {
      type: 'updated',
      job: { ...JOB, status: 'ERROR', errorMsg: 'Cancelled' },
    })
  })

  it('reports an unknown job without touching the queue', () => {
    listJobs.mockReturnValue([])

    expect(transfer.cancel('nope')).toEqual({ ok: false, error: 'job not found' })
    expect(updateJob).not.toHaveBeenCalled()
    expect(sendToRenderer).not.toHaveBeenCalled()
  })

  it('runs as many transfers at once as the transferConcurrency setting says, read live', async () => {
    const jobs = ['a', 'b', 'c'].map((name) => ({ ...JOB, id: `job-${name}`, filename: `${name}.txt`, relPath: `${name}.txt` }))
    getNextPending.mockImplementation((accept) => jobs.find((job) => accept(job)) ?? null)
    transferMock.mockImplementation(() => new Promise(() => {}))   // all still running
    getConfig.mockReturnValue({
      transferConcurrency: 2,
      connections: [{ id: 'conn-1', type: 'sftp', name: 'NAS', sftp: { remotePath: '/b' } }],
    })
    const startedIds = () => updateJob.mock.calls
      .filter(([, patch]) => patch.status === 'TRANSFERRING')
      .map(([id]) => id)
    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)
    expect(startedIds()).toEqual(['job-a', 'job-b'])

    getConfig.mockReturnValue({
      transferConcurrency: 3,
      connections: [{ id: 'conn-1', type: 'sftp', name: 'NAS', sftp: { remotePath: '/b' } }],
    })
    await vi.advanceTimersByTimeAsync(1000)
    expect(startedIds()).toEqual(['job-a', 'job-b', 'job-c'])
  })

  it('stops delivering to a listener that unsubscribed', async () => {
    getNextPending.mockReturnValueOnce({ ...JOB }).mockReturnValue(null)
    transferMock.mockResolvedValue({})
    const seen = vi.fn()
    const unsubscribe = transfer.on('started', seen)
    unsubscribe()
    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)

    expect(seen).not.toHaveBeenCalled()
  })
})
