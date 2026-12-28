// @vitest-environment node
// A batch of files raises one desktop notification when the queue goes quiet,
// not a toast per file; a batch of one reads as it always has.
import { describe, it, expect, vi, afterEach } from 'vitest'
import { createTransferEngine } from './engine.js'

const STATUS = { PENDING: 'PENDING', TRANSFERRING: 'TRANSFERRING', DONE: 'DONE', ERROR: 'ERROR' }

function setup(outcomes) {
  const jobs = outcomes.map((_outcome, index) => ({
    id: `job-${index}`, filename: `f${index}.mkv`, relPath: `f${index}.mkv`, connectionId: 'conn-1', status: STATUS.PENDING,
  }))
  const notify = vi.fn()
  const engine = createTransferEngine({
    queue: {
      STATUS,
      getNextPending: (accept) => jobs.find((job) => job.status === STATUS.PENDING && accept(job)) ?? null,
      onPending: () => () => {},
      updateJob: (id, patch) => Object.assign(jobs.find((job) => job.id === id), patch),
      listJobs: () => jobs,
      removeJob: vi.fn(),
    },
    getConnection: () => ({ id: 'conn-1', type: 'sftp', name: 'Atlas', sftp: { remotePath: '/media' } }),
    createBackend: async () => ({
      async transfer(job) {
        const outcome = outcomes[Number(job.id.split('-')[1])]
        if (outcome === 'fail') throw Object.assign(new Error('Permission denied'), { code: 3 })
        return {}
      },
    }),
    notify,
    activity: vi.fn(),
    log: vi.fn(),
  })
  return { engine, jobs, notify }
}

async function untilSettled(jobs) {
  for (let poll = 0; poll < 20 && jobs.some((job) => job.status === STATUS.PENDING || job.status === STATUS.TRANSFERRING); poll++) {
    await vi.advanceTimersByTimeAsync(800)
  }
  await vi.advanceTimersByTimeAsync(0)
}

describe('batch notifications', () => {
  afterEach(() => { vi.useRealTimers() })

  it('names the file when the batch is a single file', async () => {
    vi.useFakeTimers()
    const { engine, jobs, notify } = setup(['ok'])
    engine.start()
    await untilSettled(jobs)
    engine.stop()

    expect(notify.mock.calls).toEqual([['Transfer complete', 'f0.mkv']])
  })

  it('raises one notification for a batch of many files', async () => {
    vi.useFakeTimers()
    const { engine, jobs, notify } = setup(Array.from({ length: 12 }, () => 'ok'))
    engine.start()
    await untilSettled(jobs)
    engine.stop()

    expect(notify.mock.calls).toEqual([['Transfer complete', '12 files transferred']])
  })

  it('reports failures beside the completions, once each', async () => {
    vi.useFakeTimers()
    const { engine, jobs, notify } = setup(['ok', 'fail', 'ok', 'fail', 'fail'])
    engine.start()
    await untilSettled(jobs)
    engine.stop()

    expect(notify.mock.calls).toEqual([
      ['Transfer complete', '2 files transferred'],
      ['Transfer failed', '3 files failed'],
    ])
  })

  it('keeps the file and reason when a single file failed', async () => {
    vi.useFakeTimers()
    const { engine, jobs, notify } = setup(['fail'])
    engine.start()
    await untilSettled(jobs)
    engine.stop()

    expect(notify.mock.calls).toEqual([['Transfer failed', 'f0.mkv: Permission denied']])
  })
})
