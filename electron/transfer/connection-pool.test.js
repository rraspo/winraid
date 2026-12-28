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

function opener() {
  const clients = []
  const open = vi.fn(async () => {
    const client = fakeClient()
    clients.push(client)
    return { client, session: { id: clients.length } }
  })
  return { open, clients }
}

describe('connection pool', () => {
  beforeEach(() => { vi.useFakeTimers({ toFake: ['Date'] }) })
  afterEach(() => { vi.useRealTimers() })

  it('opens one connection per key and hands it out again after release', async () => {
    const pool = createConnectionPool()
    const { open } = opener()

    const first = await pool.acquire('conn-1', 'sig', open)
    first.release()
    const second = await pool.acquire('conn-1', 'sig', open)

    expect(open).toHaveBeenCalledTimes(1)
    expect(second.session).toBe(first.session)
    expect(pool.size()).toBe(1)
  })

  it('never shares a connection between two keys', async () => {
    const pool = createConnectionPool()
    const { open } = opener()

    const one = await pool.acquire('conn-1', 'sig', open)
    const two = await pool.acquire('conn-2', 'sig', open)

    expect(open).toHaveBeenCalledTimes(2)
    expect(two.session).not.toBe(one.session)
  })

  it('makes a second acquire of a busy key wait for the lease to end', async () => {
    const pool = createConnectionPool()
    const { open } = opener()
    const first = await pool.acquire('conn-1', 'sig', open)

    let secondLease = null
    const second = pool.acquire('conn-1', 'sig', open).then((lease) => { secondLease = lease })
    await Promise.resolve()
    expect(secondLease).toBeNull()

    first.release()
    await second
    expect(secondLease.session).toBe(first.session)
    expect(open).toHaveBeenCalledTimes(1)
  })

  it('ends and forgets a discarded connection; the next acquire opens a new one', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()

    const lease = await pool.acquire('conn-1', 'sig', open)
    lease.discard()
    expect(clients[0].ended).toBe(1)
    expect(pool.size()).toBe(0)

    await pool.acquire('conn-1', 'sig', open)
    expect(open).toHaveBeenCalledTimes(2)
  })

  it('ignores a second release or discard of the same lease', async () => {
    const pool = createConnectionPool()
    const { open, clients } = opener()

    const lease = await pool.acquire('conn-1', 'sig', open)
    lease.discard()
    lease.discard()
    lease.release()

    expect(clients[0].ended).toBe(1)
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

  it('propagates a failed open, keeps nothing, and lets the next acquire try again', async () => {
    const pool = createConnectionPool()
    const open = vi.fn()
      .mockRejectedValueOnce(new Error('All configured authentication methods failed'))
      .mockResolvedValueOnce({ client: fakeClient(), session: 'ok' })

    await expect(pool.acquire('conn-1', 'sig', open)).rejects.toThrow('authentication methods failed')
    expect(pool.size()).toBe(0)

    const lease = await pool.acquire('conn-1', 'sig', open)
    expect(lease.session).toBe('ok')
  })

  it('does not block a waiting acquire when the open before it failed', async () => {
    const pool = createConnectionPool()
    const open = vi.fn()
      .mockRejectedValueOnce(Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' }))
      .mockResolvedValueOnce({ client: fakeClient(), session: 'ok' })

    const first = pool.acquire('conn-1', 'sig', open)
    const second = pool.acquire('conn-1', 'sig', open)

    await expect(first).rejects.toMatchObject({ code: 'ECONNREFUSED' })
    expect((await second).session).toBe('ok')
  })

  describe('a connection lost while leased', () => {
    it('rejects the lease\'s lost promise with "Connection lost" when the client closes', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const lease = await pool.acquire('conn-1', 'sig', open)

      clients[0].emit('close')

      await expect(lease.lost).rejects.toThrow(/^Connection lost$/)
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

    it('does not reject a lease that already ended, nor the next lease, for a close of the old link', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const first = await pool.acquire('conn-1', 'sig', open)
      first.discard()
      const second = await pool.acquire('conn-1', 'sig', open)

      clients[0].emit('close')

      const outcome = await Promise.race([second.lost.then(() => 'resolved', () => 'rejected'), Promise.resolve('pending')])
      expect(outcome).toBe('pending')
      const firstOutcome = await Promise.race([first.lost.then(() => 'resolved', () => 'rejected'), Promise.resolve('pending')])
      expect(firstOutcome).toBe('pending')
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
      const open = async () => ({ client, session: 's' })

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

    it('lets a leased connection finish its job, then ends it on release', async () => {
      const pool = createConnectionPool()
      const { open, clients } = opener()
      const lease = await pool.acquire('conn-1', 'sig', open)

      pool.closeAll()
      expect(clients[0].ended).toBe(0)

      lease.release()
      expect(clients[0].ended).toBe(1)
      expect(pool.size()).toBe(0)
    })

    it('ends a connection whose handshake was still running when it was called', async () => {
      const pool = createConnectionPool()
      const client = fakeClient()
      let finishHandshake
      const open = () => new Promise((resolve) => { finishHandshake = () => resolve({ client, session: 's' }) })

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
