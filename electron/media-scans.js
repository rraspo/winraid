// Media scans, one per connection. The renderer learns a scan is over from a
// single `media:done`: when the walk ends, or when the user cancels it. A scan
// that was replaced by a newer one for the same connection stays silent so it
// cannot finish the newer scan on the renderer's side.

/**
 * @param {object} deps
 * @param {Function} deps.walk — mediaWalk
 * @param {(connectionId: string) => Promise<object|null>} deps.getSftp — also
 *   keeps the pooled connection alive
 * @param {(channel: string, payload: object) => void} deps.send
 * @param {(level: string, message: string) => void} deps.log
 */
export function createMediaScans({ walk, getSftp, send, log }) {
  const running = new Map()

  function isCurrent(connectionId, scan) {
    return running.get(connectionId) === scan && !scan.finished
  }

  function finish(connectionId, scan) {
    if (!isCurrent(connectionId, scan)) return
    scan.finished = true
    running.delete(connectionId)
    send('media:done', { totalMatches: scan.totalMatches, durationMs: Date.now() - scan.startTime })
  }

  async function start(connectionId, remotePath, { recursive = true } = {}) {
    running.get(connectionId)?.controller.abort()

    const scan = { controller: new AbortController(), startTime: Date.now(), totalMatches: 0, finished: false }
    running.set(connectionId, scan)

    const sftp = await getSftp(connectionId)
    if (!sftp) {
      if (running.get(connectionId) === scan) running.delete(connectionId)
      return { ok: false, error: 'Connection unavailable' }
    }
    // Cancelled (or replaced) while the connection was being opened.
    if (scan.controller.signal.aborted) return { ok: true }

    try {
      await walk(sftp, remotePath, {
        recursive,
        signal: scan.controller.signal,
        onBatch(files) {
          if (!isCurrent(connectionId, scan)) return
          scan.totalMatches += files.length
          send('media:found', { files })
        },
        onError({ path, code, msg }) {
          if (!isCurrent(connectionId, scan)) return
          send('media:error', { path, code, msg })
          log('warn', `media:scan dir error [${connectionId}] ${path}: ${msg}`)
        },
      })
      finish(connectionId, scan)
      return { ok: true }
    } catch (err) {
      if (running.get(connectionId) === scan) running.delete(connectionId)
      if (!scan.finished) send('media:error', { path: remotePath, code: err.code, msg: err.message })
      scan.finished = true
      log('error', `media:scan failed [${connectionId}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  }

  function cancel(connectionId) {
    const scan = running.get(connectionId)
    if (scan) {
      scan.controller.abort()
      finish(connectionId, scan)
    }
    return { ok: true }
  }

  return { start, cancel }
}
