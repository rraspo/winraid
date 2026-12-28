// @vitest-environment node
// How the engine drives its connection pool: idle connections close on the
// poll, every connection closes on stop(), and waking from sleep (interrupt)
// drops idle connections too, because a link that was open when the PC went
// to sleep is dead even if nothing has noticed yet. The contract suite covers
// the same rules end to end over SFTP; this pins the wiring alone.
import { describe, it, expect, vi, afterEach } from 'vitest'
import { EventEmitter } from 'events'
import { createTransferEngine } from './engine.js'
import { IDLE_CLOSE_MS } from './connection-pool.js'

const STATUS = { PENDING: 'PENDING', TRANSFERRING: 'TRANSFERRING', DONE: 'DONE', ERROR: 'ERROR' }

function fakeQueue(jobs) {
  return {
    STATUS,
    getNextPending: (accept) => jobs.find((job) => job.status === STATUS.PENDING && accept(job)) ?? null,
    onPending: () => () => {},
    updateJob: (id, patch) => Object.assign(jobs.find((job) => job.id === id), patch),
    listJobs: () => jobs,
    removeJob: vi.fn(),
  }
}

function fakeClient(clients) {
  const client = new EventEmitter()
  client.ended = 0
  client.end = () => { client.ended += 1; client.emit('close') }
  clients.push(client)
  return client
}

// A backend that leases the engine's pool the way the SFTP backend does.
function setup(jobCount = 1) {
  const jobs = Array.from({ length: jobCount }, (_unused, index) => ({
    id: `job-${index}`, filename: `f${index}.mkv`, relPath: `f${index}.mkv`, connectionId: 'conn-1', status: STATUS.PENDING,
  }))
  const clients = []
  const engine = createTransferEngine({
    queue: fakeQueue(jobs),
    getConnection: () => ({ id: 'conn-1', type: 'sftp', name: 'Atlas' }),
    createBackend: async (_conn, { connections }) => ({
      async transfer() {
        const lease = await connections.acquire('conn-1', 'sig', async () => ({
          client: fakeClient(clients),
          openSession: async () => ({ session: {}, close: () => {} }),
        }))
        lease.release()
        return {}
      },
    }),
    notify: vi.fn(),
    activity: vi.fn(),
    log: vi.fn(),
  })
  return { engine, jobs, clients }
}

async function untilDone(jobs) {
  for (let poll = 0; poll < 20 && !jobs.every((job) => job.status === STATUS.DONE); poll++) {
    await vi.advanceTimersByTimeAsync(800)
  }
  expect(jobs.every((job) => job.status === STATUS.DONE)).toBe(true)
}

describe('the engine and its connections', () => {
  afterEach(() => { vi.useRealTimers() })

  it('reuses one connection for a batch and closes it once idle for the idle period', async () => {
    vi.useFakeTimers()
    const { engine, jobs, clients } = setup(3)
    engine.start()
    await untilDone(jobs)
    expect(clients).toHaveLength(1)

    await vi.advanceTimersByTimeAsync(IDLE_CLOSE_MS - 2_000)
    expect(clients[0].ended).toBe(0)
    await vi.advanceTimersByTimeAsync(3_000)
    expect(clients[0].ended).toBe(1)
    engine.stop()
  })

  it('closes its connections on stop', async () => {
    vi.useFakeTimers()
    const { engine, jobs, clients } = setup()
    engine.start()
    await untilDone(jobs)

    engine.stop()
    expect(clients[0].ended).toBe(1)
  })

  it('drops idle connections when interrupted after the PC wakes, and the next job opens a new one', async () => {
    vi.useFakeTimers()
    const { engine, jobs, clients } = setup()
    engine.start()
    await untilDone(jobs)

    engine.interrupt('resume from sleep')
    expect(clients[0].ended).toBe(1)

    jobs.push({ id: 'job-late', filename: 'late.mkv', relPath: 'late.mkv', connectionId: 'conn-1', status: STATUS.PENDING })
    await untilDone(jobs)
    expect(clients).toHaveLength(2)
    engine.stop()
  })
})
