// SSH connections the transfer engine keeps open between jobs, one per
// configured connection. A handshake per file costs about half a second over a
// LAN, which dominated batches of small files; reusing the link removes it.
//
// This pool belongs to the transfer engine alone. The main process keeps a
// separate pool for browsing, so a long upload never holds the session a
// directory listing needs.
//
// Rules the pool keeps:
//  - one connection per key, opened on first acquire and handed out again
//    while it stays healthy; a second acquire of the same key waits for the
//    lease in use to end, so a key never has two connections;
//  - a connection is never handed out again once it errored, the server
//    closed it, its lease discarded it (an aborted SFTP write leaves the
//    channel in an unknown state) or the connection settings changed;
//  - a connection that closes or errors while leased rejects the lease's
//    `lost` promise with "Connection lost": a request pending on it may never
//    get a reply, and the job must not wait for one;
//  - closeIdle() ends connections unused for idleMs, measured with Date.now()
//    so the caller's clock (and a test's fake one) decides when that is;
//  - closeAll() ends idle connections at once and busy ones as their lease
//    ends, including a connection still being opened when it was called.

export const IDLE_CLOSE_MS = 30_000

/**
 * @param {{ idleMs?: number }} [options]
 */
export function createConnectionPool({ idleMs = IDLE_CLOSE_MS } = {}) {
  const entries = new Map()   // key -> { client, session, signature, busy, lastUsed, generation }
  const locks   = new Map()   // key -> promise that settles when the current lease ends
  let generation = 0          // bumped by closeAll(); older connections end on release

  function end(key, entry) {
    if (entries.get(key) === entry) entries.delete(key)
    try { entry.client.end() } catch { /* already closed */ }
  }

  async function take(key, signature, open) {
    const existing = entries.get(key)
    if (existing && existing.signature === signature) return existing
    if (existing) end(key, existing)

    // Taken before opening: a closeAll() that lands while the handshake is
    // still running must still close this connection when its lease ends.
    const openedIn = generation
    const opened = await open()
    const entry = {
      client: opened.client, session: opened.session, signature,
      busy: false, lastUsed: Date.now(), generation: openedIn,
      onLost: new Set(),   // the active lease's reject, while one is out
    }
    // A link the server closed, or that failed, is forgotten at once, so an
    // idle connection that died is replaced by the next acquire instead of
    // failing the job handed it.
    const forget = (cause) => {
      if (entries.get(key) === entry) entries.delete(key)
      for (const lose of [...entry.onLost]) lose(cause)
    }
    entry.client.on('close', () => forget())
    entry.client.on('error', (err) => forget(err))
    entries.set(key, entry)
    return entry
  }

  /**
   * Hands out the connection for `key`, opening it with `open` when there is
   * none (or the settings changed). Exactly one of release() or discard()
   * ends the lease; later calls are ignored. `lost` rejects with a
   * "Connection lost" error if the connection closes or errors before then;
   * race the work done on the lease against it.
   *
   * @param {string}   key        the configured connection's id
   * @param {string}   signature  changes when the connection's settings change
   * @param {() => Promise<{ client: object, session: object }>} open
   *   client: ssh2-like (end(), on('close'|'error')); session: what the lease exposes
   * @returns {Promise<{ session: object, lost: Promise<never>, release(): void, discard(): void }>}
   */
  async function acquire(key, signature, open) {
    const previous = locks.get(key) ?? Promise.resolve()
    let unlock
    const current = previous.then(() => new Promise((resolve) => { unlock = resolve }))
    locks.set(key, current)
    await previous

    const finish = () => {
      if (locks.get(key) === current) locks.delete(key)
      unlock()
    }

    let entry
    try {
      entry = await take(key, signature, open)
    } catch (err) {
      finish()
      throw err
    }
    entry.busy = true

    let lose
    const lost = new Promise((_resolve, reject) => {
      lose = (cause) => reject(Object.assign(
        new Error(cause?.message ? `Connection lost: ${cause.message}` : 'Connection lost'),
        { cause },
      ))
    })
    lost.catch(() => {})
    entry.onLost.add(lose)
    // Closed between the handshake and now: the lease is lost already.
    if (entries.get(key) !== entry) lose()

    let ended = false
    const settle = (keep) => {
      if (ended) return
      ended = true
      entry.onLost.delete(lose)
      entry.busy = false
      entry.lastUsed = Date.now()
      if (!keep || entry.generation < generation || entries.get(key) !== entry) end(key, entry)
      finish()
    }
    return {
      session: entry.session,
      lost,
      release: () => settle(true),
      discard: () => settle(false),
    }
  }

  /** Ends every connection that has not been used for idleMs; returns how many. */
  function closeIdle() {
    const now = Date.now()
    let closed = 0
    for (const [key, entry] of [...entries]) {
      if (!entry.busy && now - entry.lastUsed >= idleMs) { end(key, entry); closed += 1 }
    }
    return closed
  }

  /** Ends idle connections now and busy ones when their lease ends. */
  function closeAll() {
    generation += 1
    for (const [key, entry] of [...entries]) {
      if (!entry.busy) end(key, entry)
    }
  }

  /** Open connections, idle or busy. */
  const size = () => entries.size

  return { acquire, closeIdle, closeAll, size }
}
