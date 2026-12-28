// @vitest-environment node
// A transfer cut off by the network (the PC sleeping, Wi-Fi dropping, the NAS
// rebooting) must go back in the queue and carry on once the connection is
// back, never hang or end as a failed job the user has to retry by hand.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

const { transferMock } = vi.hoisted(() => ({ transferMock: vi.fn() }))

vi.mock('../queue.js',  () => ({ getNextPending: vi.fn(), onPending: vi.fn(() => () => {}), updateJob: vi.fn(), listJobs: vi.fn(() => []), STATUS: { PENDING: 'PENDING', TRANSFERRING: 'TRANSFERRING', DONE: 'DONE', ERROR: 'ERROR' } }))
vi.mock('../config.js', () => ({ getConfig: vi.fn() }))
vi.mock('../ipc-bridge.js', () => ({ init: vi.fn(), sendToRenderer: vi.fn(), notify: vi.fn() }))
vi.mock('../logger.js', () => ({ log: vi.fn() }))
vi.mock('../activity.js', () => ({ pushActivity: vi.fn() }))
vi.mock('../activity-format.js', () => ({
  describeActivity: vi.fn(() => ({ title: 't', detail: 'd', nav: null })),
  failureTitle: vi.fn(() => 'failed'),
}))
vi.mock('../folder-mode.js', () => ({
  shouldPruneEmptyDirs: vi.fn(() => false),
  deletesLocalAfterUpload: vi.fn(() => false),
}))
vi.mock('../local-delete.js', () => ({ deleteLocalFile: vi.fn() }))
vi.mock('../backends/sftp.js', () => ({
  createSftpBackend: vi.fn(() => ({ transfer: transferMock })),
}))

import { getNextPending, updateJob } from '../queue.js'
import { getConfig } from '../config.js'
import { notify } from '../ipc-bridge.js'
import { createAppTransferEngine } from './app-engine.js'

const transfer = createAppTransferEngine()

const JOB = { id: 'job-1', srcPath: 'C:\\watch\\a.mkv', filename: 'a.mkv', relPath: 'a.mkv', connectionId: 'conn-1' }

function networkError(code, message = code) {
  return Object.assign(new Error(message), { code })
}

const statusesWritten = () => updateJob.mock.calls.map(([, patch]) => patch.status).filter(Boolean)

beforeEach(() => {
  vi.useFakeTimers()
  transfer.resume()
  transfer.interrupt('test reset')   // clears any backoff a previous test left behind
  getConfig.mockReturnValue({ connections: [{ id: 'conn-1', type: 'sftp', name: 'NAS', sftp: { remotePath: '/b' } }] })
})

afterEach(() => {
  transfer.stop()
  vi.useRealTimers()
  vi.clearAllMocks()
})

describe('worker — transfers interrupted by the network', () => {
  for (const [label, err] of [
    ['a reset connection', networkError('ECONNRESET')],
    ['an unreachable host', networkError('EHOSTUNREACH')],
    ['a dead SSH session', new Error('Keepalive timeout')],
    ['an aborted transfer', networkError('ABORT_ERR', 'Transfer interrupted')],
  ]) {
    it(`re-queues the job after ${label} instead of failing it`, async () => {
      getNextPending.mockReturnValueOnce({ ...JOB }).mockReturnValue(null)
      transferMock.mockRejectedValueOnce(err)

      transfer.start()
      await vi.advanceTimersByTimeAsync(1000)

      expect(statusesWritten()).toEqual(['TRANSFERRING', 'PENDING'])
      expect(notify).not.toHaveBeenCalledWith('Transfer failed', expect.anything())
    })
  }

  it('still fails the job for an error the network did not cause', async () => {
    getNextPending.mockReturnValueOnce({ ...JOB }).mockReturnValue(null)
    transferMock.mockRejectedValueOnce(new Error('Permission denied'))

    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)

    expect(statusesWritten()).toEqual(['TRANSFERRING', 'ERROR'])
  })

  it('waits before trying again, so a NAS that is down is not hammered', async () => {
    // The store hands out the job whenever the engine would take it.
    getNextPending.mockImplementation((accept) => (accept({ ...JOB }) ? { ...JOB } : null))
    transferMock.mockRejectedValue(networkError('ECONNREFUSED'))

    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)
    expect(transferMock).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(3000)
    expect(transferMock).toHaveBeenCalledTimes(1)

    await vi.advanceTimersByTimeAsync(5000)
    expect(transferMock).toHaveBeenCalledTimes(2)
  })

  it('interruptTransfer aborts the transfer in flight and retries it at once', async () => {
    // Handed out twice (the first run, then its retry), each time the engine would take it.
    let handOuts = 2
    getNextPending.mockImplementation((accept) => {
      if (handOuts === 0 || !accept({ ...JOB })) return null
      handOuts -= 1
      return { ...JOB }
    })
    let signal
    transferMock
      .mockImplementationOnce((_job, _progress, opts) => {
        signal = opts.signal
        return new Promise((_resolve, reject) => {
          opts.signal.addEventListener('abort', () => reject(networkError('ABORT_ERR', 'Transfer interrupted')))
        })
      })
      .mockResolvedValueOnce({})

    transfer.start()
    await vi.advanceTimersByTimeAsync(1000)
    expect(signal.aborted).toBe(false)

    transfer.interrupt('system resumed from sleep')
    await vi.advanceTimersByTimeAsync(1000)

    expect(signal.aborted).toBe(true)
    expect(transferMock).toHaveBeenCalledTimes(2)
    expect(statusesWritten()).toEqual(['TRANSFERRING', 'PENDING', 'TRANSFERRING', 'DONE'])
  })
})
