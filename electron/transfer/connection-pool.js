// SSH connections the transfer engine keeps open between jobs, one per
// configured connection. A handshake per file costs about half a second over a
// LAN, which dominated batches of small files; reusing the link removes it.
//
// This pool belongs to the transfer engine alone. The main process keeps a
// separate pool for browsing, so a long upload never holds the session a
// directory listing needs.
//
// Several jobs of one configured connection run at once over its single SSH
// connection, each on its own session (an SFTP channel). One channel per job,
// rather than all jobs sharing one channel, because:
//  - an aborted SFTP write leaves its channel in an unknown state; with its
//    own channel the cancelled job closes just that, and the jobs beside it
//    carry on over the same connection;
//  - every channel has its own SSH flow-control window, so parallel jobs add
//    throughput instead of queueing behind one window.
// OpenSSH allows 10 sessions per connection by default (MaxSessions), which
// is why the engine caps transfers at once below that.
//
// Rules the pool keeps:
//  - one connection per key, opened on first acquire; acquires that arrive
//    while it is still being opened wait for that same handshake, so a key
//    never has two connections and an unreachable NAS is dialled once;
//  - every lease gets a session of its own; a released session is handed to
//    the next lease, a discarded one is closed (its connection stays);
//  - a connection is never handed out again once it errored, the server
//    closed it, a lease retired it (an error that may mean the link itself
//    broke) or the connection settings changed; a retired connection ends
//    when its last lease does, so the jobs still on it are not cut off;
//  - a connection that closes or errors rejects the `lost` promise of every
//    lease on it with "Connection lost": a request pending on it may never get
//    a reply, and no job must wait for one. A session that ends on its own
//    rejects only its own lease's `lost`;
//  - closeIdle() ends connections with no lease for idleMs, measured with
//    Date.now() so the caller's clock (and a test's fake one) decides when;
//  - closeAll() ends idle connections at once and busy ones when their last
//    lease ends, including a connection still being opened when it was
//    called; none of them is handed out again.

export const IDLE_CLOSE_MS = 30_000

/**
 * @param {{ idleMs?: number }} [options]
 */
export function createConnectionPool({ idleMs = IDLE_CLOSE_MS } = {}) {
  const entries  = new Map()   // key -> the connection the next acquire uses
  const retiring = new Set()   // connections handed out no more, ended at their last lease
  const opening  = new Map()   // key -> { signature, promise } while a handshake runs
  let generation = 0           // bumped by closeAll(); older connections are retired

  function end(entry) {
    entry.dead = true
    if (entries.get(entry.key) === entry) entries.delete(entry.key)
    retiring.delete(entry)
    try { entry.client.end() } catch { /* already closed */ }
  }

  // Stops handing the connection out; it ends once no lease holds it.
  function retire(entry) {
    if (entries.get(entry.key) === entry) entries.delete(entry.key)
    if (entry.leases.size === 0) end(entry)
    else retiring.add(entry)
  }

  function connect(key, signature, open) {
    const pending = opening.get(key)
    if (pending && pending.signature === signature) return pending.promise

    // Taken before opening: a closeAll() that lands while the handshake is
    // still running must still close this connection when its leases end.
    const openedIn = generation
    const promise = (async () => {
      const opened = await open()
      const entry = {
        key, signature, client: opened.client, openSession: opened.openSession,
        generation: openedIn, leases: new Set(), idleSessions: [],
        lastUsed: Date.now(), dead: false, shared: {},
      }
      // A link the server closed, or that failed, is forgotten at once, so an
      // idle connection that died is replaced by the next acquire instead of
      // failing the job handed it.
      const forget = (cause) => {
        entry.dead = true
        if (entries.get(key) === entry) entries.delete(key)
        retiring.delete(entry)
        for (const lease of [...entry.leases]) lease.lose(cause)
      }
      entry.client.on('close', () => forget())
      entry.client.on('error', (err) => forget(err))
      if (openedIn === generation) {
        const previous = entries.get(key)
        if (previous) retire(previous)
        entries.set(key, entry)
      } else {
        retiring.add(entry)
      }
      return entry
    })()
    opening.set(key, { signature, promise })
    const clear = () => { if (opening.get(key)?.promise === promise) opening.delete(key) }
    promise.then(clear, clear)
    return promise
  }

  async function openSession(entry) {
    const reused = entry.idleSessions.pop()
    if (reused) return reused
    const session = { value: null, close: null, dead: false, closing: false, lease: null }
    const opened = await entry.openSession((cause) => {
      if (session.closing) return
      session.dead = true
      entry.idleSessions = entry.idleSessions.filter((candidate) => candidate !== session)
      session.lease?.lose(cause)
    })
    session.value = opened.session
    session.close = () => {
      session.closing = true
      session.dead = true
      try { opened.close() } catch { /* channel already gone */ }
    }
    return session
  }

  /**
   * Hands out a session on the connection for `key`, opening the connection
   * with `open` when there is none (or the settings changed). Exactly one of
   * release(), discard() or retire() ends the lease; later calls are ignored.
   * discard() closes the lease's session; retire() also stops handing the
   * connection out. `lost`
   * rejects with a "Connection lost" error if the connection or the session
   * goes away before then; race the work done on the lease against it.
   *
   * @param {string}   key        the configured connection's id
   * @param {string}   signature  changes when the connection's settings change
   * @param {() => Promise<{ client: object, openSession: Function }>} open
   *   client: ssh2-like (end(), on('close'|'error'));
   *   openSession(onLost): Promise<{ session, close() }> opens one session on
   *   the client and calls onLost(cause?) if that session ends on its own
   *
   * `shared` is an object that lives exactly as long as the connection, the
   * same one for every lease on it: what the leases learn about the server
   * (folders known to exist) is kept there and forgotten with the connection.
   *
   * @returns {Promise<{ session: object, shared: object, lost: Promise<never>, release(): void, discard(): void, retire(): void }>}
   */
  async function acquire(key, signature, open) {
    let entry = entries.get(key)
    if (entry && entry.signature !== signature) {
      retire(entry)
      entry = null
    }
    entry = entry ?? await connect(key, signature, open)

    let lose
    const lost = new Promise((_resolve, reject) => {
      lose = (cause) => reject(Object.assign(
        new Error(cause?.message ? `Connection lost: ${cause.message}` : 'Connection lost'),
        { cause },
      ))
    })
    lost.catch(() => {})
    // Counted before the session opens, so a closeAll() or a settings change
    // in the meantime does not end the connection under this lease.
    const record = { lose }
    entry.leases.add(record)

    let session
    try {
      session = await openSession(entry)
    } catch (err) {
      entry.leases.delete(record)
      if (retiring.has(entry) && entry.leases.size === 0) end(entry)
      throw err
    }
    session.lease = record
    // Closed between the handshake and now: the lease is lost already.
    if (entry.dead || session.dead) lose()

    let ended = false
    const settle = (outcome) => {
      if (ended) return
      ended = true
      entry.leases.delete(record)
      session.lease = null
      entry.lastUsed = Date.now()
      const reusable = outcome === 'keep' && !session.dead && !entry.dead && entries.get(key) === entry
      if (reusable) entry.idleSessions.push(session)
      else session.close()
      if (outcome === 'retire' && !entry.dead) retire(entry)
      else if (retiring.has(entry) && entry.leases.size === 0) end(entry)
    }
    return {
      session: session.value,
      shared: entry.shared,
      lost,
      release: () => settle('keep'),
      discard: () => settle('discard'),
      retire: () => settle('retire'),
    }
  }

  /** Ends every connection with no lease for idleMs; returns how many. */
  function closeIdle() {
    const now = Date.now()
    let closed = 0
    for (const entry of [...entries.values()]) {
      if (entry.leases.size === 0 && now - entry.lastUsed >= idleMs) { end(entry); closed += 1 }
    }
    return closed
  }

  /** Ends idle connections now and busy ones when their last lease ends. */
  function closeAll() {
    generation += 1
    for (const entry of [...entries.values()]) retire(entry)
  }

  /** Open connections, idle, busy or retiring. */
  const size = () => entries.size + retiring.size

  return { acquire, closeIdle, closeAll, size }
}
