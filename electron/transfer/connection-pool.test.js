// @vitest-environment node
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { EventEmitter } from 'events'
import { createConnectionPool, IDLE_CLOSE_MS } from './connection-pool.js'

// An ssh2-like client: end() closes it and emits 'close'; the server dropping
// it emits 'close' alone.
function fakeClient() {
  const client = new EventEmitter()
  client.ended = 0
  client.end = () => {
    client.ended += 1
    client.emit('close')
  }
  return client
}

// Opens fake connections; each hands out sessions that carry the number of
// the connection they belong to (id) and can be ended from the server side.
function opener() {
  const clients = []
  const sessions = []
  const open = vi.fn(async () => {
    const client = fakeClient()
    clients.push(client)
    const id = clients.length
    return {
      client,
      openSession: async (onLost) => {
        const session = { id, closed: 0, endByServer: () => onLost() }
        sessions.push(session)
        return { session, close: () => { session.closed += 1 } }
      },
    }
  })
  return { open, clients, sessions }
}

const settledState = (promise) =>
  Promise.race([promise.then(() => 'resolved', () => 'rejected'), Promise.resolve('pending')])

describe('connection pool', () => {
  beforeEach(() => { vi.useFakeTimers({ toFake: ['Date'] }) })
  afterEach(() => { vi.useRealTimers() })

  it('opens one connection per key and hands its session out again after release', async () => {
    const pool = createConnectionPool()
    const { open } = opener()

    const first = await pool.acquire('conn-1', 'sig', open)
    first.release()
    const second = await pool.acquire('conn-1', 'sig', open)

    expect(open).toHaveBeenCalledTimes(1)
    expect(second.session).toBe(first.session)
    expect(pool.size()).toBe(1)
  })

  it('gives every lease on a connection the same shared object, and a new connection a fresh one', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    const first = await pool.acquire('conn-1', 'sig', open)
    const beside = await pool.acquire('conn-1', 'sig', open)
    first.shared.note = 'seen'

    expect(beside.shared).toBe(first.shared)
    first.release()
    beside.release()
    clients[0].emit('close')
    const fresh = await pool.acquire('conn-1', 'sig', open)
    expect(fresh.shared).toEqual({})
  })

  it('never shares a connection between two keys', async () => {
    const pool = createConnectionPool()
    const { open } = opener()

    const one = await pool.acquire('conn-1', 'sig', open)
    const two = await pool.acquire('conn-2', 'sig', open)

    expect(open).toHaveBeenCalledTimes(2)
    expect(two.session.id).not.toBe(one.session.id)
  })

  it('gives leases held at once a session each, over the one connection', async () => {
    const pool = createConnectionPool()
    const { open } = opener()

    const leases = await Promise.all([1, 2, 3].map(() => pool.acquire('conn-1', 'sig', open)))

    expect(open).toHaveBeenCalledTimes(1)
    expect(new Set(leases.map((lease) => lease.session)).size).toBe(3)
    expect(leases.map((lease) => lease.session.id)).toEqual([1, 1, 1])
  })

  it('makes acquires that arrive during a handshake share it, so a failure dials once and reaches them all', async () => {
    const pool = createConnectionPool()
    const refused = Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' })
    const open = vi.fn(async () => { throw refused })

    const outcomes = await Promise.allSettled([1, 2, 3].map(() => pool.acquire('conn-1', 'sig', open)))

    expect(open).toHaveBeenCalledTimes(1)
    expect(outcomes.map((outcome) => outcome.reason)).toEqual([refused, refused, refused])
    expect(pool.size()).toBe(0)
  })

  it('closes a discarded lease\'s session and keeps the connection for the next lease', async () => {
    const pool = createConnectionPool()
    const { open, clients, sessions } = opener()

    const lease = await pool.acquire('conn-1', 'sig', open)
    lease.discard()
    expect(sessions[0].closed).toBe(1)
    expect(clients[0].ended).toBe(0)

    const next = await pool.acquire('conn-1', 'sig', open)
    expect(open).toHaveBeenCalledTimes(1)
    expect(next.session).not.toBe(sessions[0])
  })

  it('never hands a retired connection out again, and ends it once its last lease ends', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    const broken = await pool.acquire('conn-1', 'sig', open)
    const beside = await pool.acquire('conn-1', 'sig', open)

    broken.retire()
    expect(clients[0].ended).toBe(0)   // the job beside it is not cut off
    const fresh = await pool.acquire('conn-1', 'sig', open)
    expect(fresh.session.id).toBe(2)

    beside.release()
    expect(clients[0].ended).toBe(1)
  })

  it('ignores a second release, discard or retire of the same lease', async () => {
    const pool = createConnectionPool()
    const { open, clients, sessions } = opener()

    const lease = await pool.acquire('conn-1', 'sig', open)
    lease.discard()
    lease.discard()
    lease.retire()
    lease.release()

    expect(sessions[0].closed).toBe(1)
    expect(clients[0].ended).toBe(0)
  })

  it('replaces an idle connection the server closed', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    ;(await pool.acquire('conn-1', 'sig', open)).release()

    clients[0].emit('close')
    expect(pool.size()).toBe(0)

    const lease = await pool.acquire('conn-1', 'sig', open)
    expect(lease.session.id).toBe(2)
  })

  it('replaces an idle connection that reported an error', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    ;(await pool.acquire('conn-1', 'sig', open)).release()

    clients[0].emit('error', new Error('read ECONNRESET'))

    const lease = await pool.acquire('conn-1', 'sig', open)
    expect(lease.session.id).toBe(2)
  })

  it('does not keep a connection the server closed while it was leased, even when released', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    const lease = await pool.acquire('conn-1', 'sig', open)

    clients[0].emit('close')
    lease.release()

    expect(pool.size()).toBe(0)
    expect((await pool.acquire('conn-1', 'sig', open)).session.id).toBe(2)
  })

  it('opens a new connection when the settings changed, ending the old one', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    ;(await pool.acquire('conn-1', 'old-password', open)).release()

    const lease = await pool.acquire('conn-1', 'new-password', open)

    expect(clients[0].ended).toBe(1)
    expect(lease.session.id).toBe(2)
  })

  it('lets a lease on the old settings finish before ending that connection', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()
    const old = await pool.acquire('conn-1', 'old-password', open)

    const lease = await pool.acquire('conn-1', 'new-password', open)
    expect(lease.session.id).toBe(2)
    expect(clients[0].ended).toBe(0)

    old.release()
    expect(clients[0].ended).toBe(1)
  })

  it('propagates a failed open, keeps nothing, and lets the next acquire try again', async () => {
    const pool = createConnectionPool()
    const { open: workingOpen } = opener()
    const open = vi.fn()
      .mockRejectedValueOnce(new Error('All configured authentication methods failed'))
      .mockImplementationOnce(workingOpen)

    await expect(pool.acquire('conn-1', 'sig', open)).rejects.toThrow('authentication methods failed')
    expect(pool.size()).toBe(0)

    const lease = await pool.acquire('conn-1', 'sig', open)
    expect(lease.session.id).toBe(1)
  })

  it('propagates a session that cannot be opened, and keeps the connection', async () => {
    const pool = createConnectionPool()
    const client = fakeClient()
    const openSession = vi.fn()
      .mockRejectedValueOnce(new Error('Channel open failure'))
      .mockResolvedValueOnce({ session: 'second', close: () => {} })
    const open = vi.fn(async () => ({ client, openSession }))

    await expect(pool.acquire('conn-1', 'sig', open)).rejects.toThrow('Channel open failure')
    const lease = await pool.acquire('conn-1', 'sig', open)

    expect(lease.session).toBe('second')
    expect(open).toHaveBeenCalledTimes(1)
  })

  describe('a connection lost while leased', () => {
    it('rejects the lost promise of every lease on it with "Connection lost" when the client closes', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const leases = await Promise.all([1, 2].map(() => pool.acquire('conn-1', 'sig', open)))

      clients[0].emit('close')

      for (const lease of leases) await expect(lease.lost).rejects.toThrow(/^Connection lost$/)
      expect(pool.size()).toBe(0)
    })

    it('names the cause when the client errors', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const lease = await pool.acquire('conn-1', 'sig', open)
      const cause = Object.assign(new Error('read ECONNRESET'), { code: 'ECONNRESET' })

      clients[0].emit('error', cause)

      await expect(lease.lost).rejects.toMatchObject({ message: 'Connection lost: read ECONNRESET', cause })
    })

    it('rejects only its own lease when a session ends on its own, and never reuses that session', async () => {
      const pool = createConnectionPool()
      const { open, sessions } = opener()
      const ended = await pool.acquire('conn-1', 'sig', open)
      const beside = await pool.acquire('conn-1', 'sig', open)

      sessions[0].endByServer()

      await expect(ended.lost).rejects.toThrow('Connection lost')
      expect(await settledState(beside.lost)).toBe('pending')
      ended.release()
      const next = await pool.acquire('conn-1', 'sig', open)
      expect(next.session).not.toBe(sessions[0])
    })

    it('does not reject a lease that already ended, nor the next lease, for a close of the old link', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const first = await pool.acquire('conn-1', 'sig', open)
      first.retire()
      const second = await pool.acquire('conn-1', 'sig', open)

      clients[0].emit('close')

      expect(await settledState(second.lost)).toBe('pending')
      expect(await settledState(first.lost)).toBe('pending')
    })

    it('rejects at once when the connection closed between the handshake and the hand-out', async () => {
      const pool = createConnectionPool()
      const client = fakeClient()
      // Close right after the pool starts watching the client, before
      // acquire() has handed the lease out.
      const watch = client.on.bind(client)
      client.on = (name, listener) => {
        watch(name, listener)
        if (name === 'error') queueMicrotask(() => client.emit('close'))
        return client
      }
      const open = async () => ({ client, openSession: async () => ({ session: 's', close: () => {} }) })

      const lease = await pool.acquire('conn-1', 'sig', open)

      await expect(lease.lost).rejects.toThrow('Connection lost')
    })
  })

  describe('closing idle connections', () => {
    it('ends a connection idle for the idle period, not before', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      ;(await pool.acquire('conn-1', 'sig', open)).release()

      vi.advanceTimersByTime(IDLE_CLOSE_MS - 1)
      pool.closeIdle()
      expect(clients[0].ended).toBe(0)

      vi.advanceTimersByTime(1)
      expect(pool.closeIdle()).toBe(1)
      expect(clients[0].ended).toBe(1)
      expect(pool.size()).toBe(0)
    })

    it('measures idleness from the last release, so steady use keeps it open', async () => {
      const pool = createConnectionPool({ idleMs: 1_000 })
      const { open, clients } = opener()
      for (let round = 0; round < 3; round++) {
        ;(await pool.acquire('conn-1', 'sig', open)).release()
        vi.advanceTimersByTime(900)
        pool.closeIdle()
      }
      expect(open).toHaveBeenCalledTimes(1)
      expect(clients[0].ended).toBe(0)
    })

    it('never ends a connection that is leased, however long the job runs', async () => {
      const pool = createConnectionPool({ idleMs: 1_000 })
      const { open, clients } = opener()
      const lease = await pool.acquire('conn-1', 'sig', open)

      vi.advanceTimersByTime(60_000)
      pool.closeIdle()
      expect(clients[0].ended).toBe(0)
      lease.release()
      expect(pool.size()).toBe(1)
    })
  })

  describe('closeAll', () => {
    it('ends idle connections at once', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      ;(await pool.acquire('conn-1', 'sig', open)).release()
      ;(await pool.acquire('conn-2', 'sig', open)).release()

      pool.closeAll()

      expect(clients.map((client) => client.ended)).toEqual([1, 1])
      expect(pool.size()).toBe(0)
    })

    it('lets leased connections finish their jobs, then ends them at the last release', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const leases = await Promise.all([1, 2].map(() => pool.acquire('conn-1', 'sig', open)))

      pool.closeAll()
      leases[0].release()
      expect(clients[0].ended).toBe(0)

      leases[1].release()
      expect(clients[0].ended).toBe(1)
      expect(pool.size()).toBe(0)
    })

    it('hands no connection it retired to a later acquire', async () => {
      const pool = createConnectionPool()
      const { open } = opener()
      const leased = await pool.acquire('conn-1', 'sig', open)

      pool.closeAll()
      const next = await pool.acquire('conn-1', 'sig', open)

      expect(next.session.id).toBe(2)
      leased.release()
    })

    it('ends a connection whose handshake was still running when it was called', async () => {
      const pool = createConnectionPool()
      const client = fakeClient()
      let finishHandshake
      const opened = { client, openSession: async () => ({ session: 's', close: () => {} }) }
      const open = () => new Promise((resolve) => { finishHandshake = () => resolve(opened) })

      const pending = pool.acquire('conn-1', 'sig', open)
      await Promise.resolve()
      pool.closeAll()
      finishHandshake()
      ;(await pending).release()

      expect(client.ended).toBe(1)
      expect(pool.size()).toBe(0)
    })

    it('keeps connections opened after it, so a restarted engine reuses again', async () => {
      const pool = createConnectionPool()
      const { open } = opener()
      pool.closeAll()

      ;(await pool.acquire('conn-1', 'sig', open)).release()
      ;(await pool.acquire('conn-1', 'sig', open)).release()

      expect(open).toHaveBeenCalledTimes(1)
    })
  })
})
