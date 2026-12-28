import { shouldPruneEmptyDirs, deletesLocalAfterUpload } from '../folder-mode.js'
import { describeActivity, failureTitle } from '../activity-format.js'
import { deleteLocalFile } from '../local-delete.js'
import { createConnectionPool } from './connection-pool.js'

// Remote directory a job's file lands in (for the upload activity's nav target).
// Same base the backends write to: a drag-and-drop job lands under the folder
// it was dropped on, a watched file under the connection's remote root.
function uploadDestDir(conn, job) {
  const base = job.remoteDest ?? conn?.sftp?.remotePath ?? conn?.smb?.remotePath ?? ''
  const full = `${base}/${job.relPath ?? job.filename}`.replace(/\/+/g, '/')
  return full.slice(0, full.lastIndexOf('/')) || '/'
}

const POLL_INTERVAL_MS = 800   // how often to check for new jobs when idle

// A transfer the network cut off waits before the queue tries again: 5 s,
// doubling up to a minute, so a NAS that is down is not dialled every tick.
const RETRY_BASE_MS = 5_000
const RETRY_MAX_MS  = 60_000

const PROGRESS_THROTTLE_MS = 100

// Errors that mean the connection went away, not that the job is wrong: the
// PC slept, the network dropped, the NAS rebooted, or the transfer was
// interrupted on purpose (see interrupt).
const NETWORK_CODES = new Set([
  'ABORT_ERR', 'ECONNRESET', 'ECONNREFUSED', 'ECONNABORTED', 'ETIMEDOUT', 'EPIPE',
  'EHOSTUNREACH', 'EHOSTDOWN', 'ENETUNREACH', 'ENETDOWN', 'ENOTFOUND', 'EAI_AGAIN',
])
const NETWORK_MESSAGES = [
  'Keepalive timeout', 'Timed out while waiting for handshake', 'No response from server',
  'Not connected', 'Connection lost', 'Channel open failure',
]

export function isNetworkError(err) {
  if (NETWORK_CODES.has(err?.code)) return true
  const message = err?.message ?? ''
  return NETWORK_MESSAGES.some((fragment) => message.includes(fragment))
}

const AUTH_FAILED = 'Authentication failed'

function friendlyError(err) {
  const msg = err.message ?? String(err)
  if (err.code === 'ENOENT' || msg.startsWith('ENOENT')) return 'Source file not found'
  if (msg === 'No such file') return 'Remote path not found'
  if (err.code === 'ECONNREFUSED' || msg.includes('ECONNREFUSED')) return 'Connection refused'
  if (err.code === 'ETIMEDOUT' || msg.includes('timed out') || msg.includes('ETIMEDOUT')) return 'Connection timed out'
  if (msg.toLowerCase().includes('authentication failed') || msg.includes('All configured authentication methods failed')) return AUTH_FAILED
  if (msg.includes('Permission denied')) return 'Permission denied'
  return msg.length > 60 ? msg.slice(0, 57) + '\u2026' : msg
}

// mirror_clean helper: remove empty ancestor dirs up to the watch root.
async function removeEmptyDirs(watchRoot, filePath, log) {
  const { readdir, rmdir } = await import('fs/promises')
  const { dirname, resolve } = await import('path')

  const root = resolve(watchRoot)
  let current = resolve(dirname(filePath))

  while (current !== root && current.startsWith(root)) {
    try {
      const entries = await readdir(current)
      if (entries.length > 0) break
      await rmdir(current)
      log('info', `Removed empty dir: ${current}`)
      current = dirname(current)
    } catch {
      break
    }
  }
}

/**
 * The transfer engine: polls the queue, uploads one job at a time through a
 * backend, and reports what happened as events. It owns scheduling, retry and
 * backoff, the delete-local follow-up and cancellation; it knows nothing about
 * Electron. Everything it touches is injected.
 *
 * @param {object}   deps
 * @param {object}   deps.queue          queue store: getNextPending, updateJob, listJobs, removeJob, STATUS
 * @param {Function} deps.getConnection  (connectionId) => connection config | null
 * @param {Function} deps.createBackend  async (connection, { connections }) => { transfer(job, onProgress, options) }
 *                                       connections: the engine's own connection pool (connection-pool.js)
 * @param {Function} deps.notify         (title, body) desktop notification
 * @param {Function} deps.activity       (entry) pushes an activity-feed entry
 * @param {Function} deps.log            (level, message)
 *
 * Events (on(event, fn) returns an unsubscribe). Every payload that carries a
 * `job` holds the job as the renderer shows it after the change:
 *   started   { job }
 *   progress  { jobId, percent, bytesTransferred, totalBytes }
 *   done      { job, landedName }
 *   skipped   { job }                       already on the remote, nothing sent
 *   conflict  { job, message }              duplicate name on a delete-local connection
 *   failed    { job, message }
 *   requeued  { job }                       network failure, back to PENDING
 *   cancelled { jobId, removed: true }      a pending job taken out of the queue
 *             { jobId, job }                a running job marked cancelled
 *             { jobId, job, afterTransfer: true }  its transfer then ended
 */
export function createTransferEngine({ queue, getConnection, createBackend, notify, activity, log }) {
  const { STATUS } = queue
  const listeners = new Map()

  let timer           = null   // setInterval handle
  let isProcessing    = false  // mutex — prevents overlapping transfers
  let paused          = false  // when true, tick skips dequeuing (in-flight job still finishes)
  let inFlight        = null   // AbortController of the transfer running now
  let inFlightJobId   = null   // the job that transfer belongs to
  let retryAt         = 0      // no dequeuing before this time, after a network failure
  let networkFailures = 0      // consecutive network failures, for the backoff

  // SSH connections kept open between jobs, one per configured connection.
  // Closed after 30 s without a job (checked on every poll), on stop(), and on
  // interrupt().
  const connections = createConnectionPool()

  function emit(event, payload) {
    for (const listener of [...(listeners.get(event) ?? [])]) listener(payload)
  }

  function on(event, listener) {
    if (!listeners.has(event)) listeners.set(event, new Set())
    listeners.get(event).add(listener)
    return () => listeners.get(event)?.delete(listener)
  }

  /** Idempotent: starts the poll loop if it isn't already running. */
  function start() {
    if (timer) return
    timer = setInterval(tick, POLL_INTERVAL_MS)
    log('info', 'Transfer worker started.')
  }

  /**
   * Stops the poll loop (app quit / watcher stop) and closes the engine's
   * connections. A transfer already running finishes; its connection closes
   * when it does.
   */
  function stop() {
    if (timer) {
      clearInterval(timer)
      timer = null
    }
    connections.closeAll()
    log('info', 'Transfer worker stopped.')
  }

  const isRunning = () => timer !== null

  /** Prevents dequeuing new jobs. The in-flight job finishes normally. */
  function pause() {
    paused = true
    log('info', 'Transfer worker paused.')
  }

  function resume() {
    paused = false
    log('info', 'Transfer worker resumed.')
  }

  /**
   * Aborts the transfer in flight (it goes back in the queue) and retries
   * without waiting out the backoff. Used after the PC wakes, when the
   * connection the transfer was using is gone even if nothing has noticed yet.
   */
  function interrupt(reason) {
    retryAt = 0
    networkFailures = 0
    // Idle connections opened before the sleep are as dead as the one in
    // flight; handing one to the next job would stall it until keepalives
    // give up. They are reopened on demand.
    connections.closeAll()
    if (!inFlight) return
    log('warn', `Interrupting the transfer in flight: ${reason}`)
    inFlight.abort()
  }

  /**
   * The user cancelling a queue row. A pending job leaves the queue; a running
   * one is marked cancelled and its transfer aborted (the bytes already sent
   * stay on the remote, the local source is kept).
   */
  function cancel(jobId) {
    const job = queue.listJobs().find((candidate) => candidate.id === jobId)
    if (!job) return { ok: false, error: 'job not found' }

    if (job.status === STATUS.PENDING) {
      queue.updateJob(jobId, { status: STATUS.ERROR, errorMsg: 'Cancelled' })
      queue.removeJob(jobId)
      emit('cancelled', { jobId, removed: true })
    } else if (job.status === STATUS.TRANSFERRING) {
      queue.updateJob(jobId, { status: STATUS.ERROR, errorMsg: 'Cancelled' })
      emit('cancelled', { jobId, job: { ...job, status: STATUS.ERROR, errorMsg: 'Cancelled' } })
      if (inFlightJobId === jobId) {
        log('info', `Aborting the cancelled transfer of ${job.filename}`)
        inFlight.abort()
      }
    }
    return { ok: true }
  }

  async function tick() {
    const closed = connections.closeIdle()
    if (closed > 0) log('info', `Closed ${closed} idle transfer connection(s).`)
    if (isProcessing) return
    if (paused) return
    if (Date.now() < retryAt) return

    const job = queue.getNextPending()
    if (!job) return

    isProcessing = true
    try {
      await processJob(job)
    } catch (err) {
      // Unexpected error in the engine itself (not a backend error)
      log('error', `Worker crash on job ${job.id.slice(0, 8)}: ${err.message}`)
      markError(job, `Unexpected worker error: ${err.message}`)
    } finally {
      isProcessing = false
    }
  }

  async function processJob(job) {
    log('info', `Transferring: ${job.filename} [${job.connectionId?.slice(0, 8) ?? '?'}]`)

    markTransferring(job)

    const conn = getConnection(job.connectionId)
    if (!conn) {
      markError(job, 'Connection not found or deleted.')
      return
    }

    let backend
    try {
      backend = await createBackend(conn, { connections })
    } catch (err) {
      markError(job, `Backend init failed: ${err.message}`)
      return
    }

    inFlight = new AbortController()
    inFlightJobId = job.id
    try {
      const result = await backend.transfer(job, makeProgressHandler(job), {
        signal: inFlight.signal,
        // Delete-local connections must never skip past or overwrite a remote
        // file this job did not write — the local source is about to be destroyed.
        protectPreexisting: deletesLocalAfterUpload(conn),
        renameDuplicates:   !!conn.renameDuplicates,
        // The backend commits its resolved target (possibly a "name (n)"
        // duplicate) before the first byte, so a retry resumes the same path
        // instead of treating its own partial upload as a foreign duplicate.
        onUploadStart: (targetRelPath) => queue.updateJob(job.id, { targetRelPath }),
      })

      if (result?.conflict) {
        const conflictMsg = 'Already exists on remote — local file kept'
        markError(job, conflictMsg, undefined, 'conflict')
        notify('Transfer failed', `${job.filename}: ${conflictMsg}`)
        log('warn', `Duplicate name on remote (not uploaded): ${job.filename} [${conn.name ?? job.connectionId?.slice(0, 8)}]`)
        activity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: conflictMsg, nav: null })
        return
      }

      networkFailures = 0
      // A renamed upload landed under "name (n).ext" — report that name.
      const landedName = result?.renamedTo?.split('/').pop() ?? job.filename
      const completed = markDone(job, result?.skipped ? 'skipped' : 'done', landedName)

      // markDone already declined to overwrite a terminal ERROR status above,
      // meaning the job was cancelled while this transfer was still running.
      // Bytes already written to the remote stay there (no mid-transfer abort),
      // but the local source must survive: skip the completion notification,
      // activity entry, local-source unlink, and empty-dir prune below.
      if (!completed) {
        log('warn', `Local source kept: transfer for ${job.filename} was cancelled while in flight.`)
        return
      }

      if (result?.skipped) {
        log('info', `Skipped (already on remote): ${job.filename}`)
      } else {
        notify('Transfer complete', landedName)
        log('info', `Done: ${job.filename}${landedName !== job.filename ? ` (as ${landedName})` : ''}`)
        const { title, detail, nav } = describeActivity('upload', { name: landedName, destDir: uploadDestDir(conn, job) })
        activity({ type: 'upload', level: 'info', connectionId: job.connectionId, title, detail, nav })
      }

      // Delete the local source file when the connection is a delete-local flow
      // (move operation, or mirror_clean's copy-then-clean-local).
      // A skip moved nothing this run, so it normally keeps the source: the
      // remote copy may be someone else's, or a stale stub. The exception is a
      // move resuming its own upload (targetRelPath set): the same-size remote
      // copy is the one this job finished before the app went down, so the
      // move is completed. mirror_clean only cleans up after a transfer it
      // made, so it keeps a skipped source either way.
      // NOTE: mirror_clean NEVER touches remote files — it only cleans the local side.
      const finishesResumedMove = !!result?.skipped && job.targetRelPath != null && conn.operation === 'move'
      const shouldDeleteLocal = deletesLocalAfterUpload(conn) && (!result?.skipped || finishesResumedMove)
      if (shouldDeleteLocal) {
        const deleteResult = await deleteLocalFile(job.srcPath)
        if (!deleteResult.ok) {
          log('warn', `Could not delete local source after transfer: ${deleteResult.error}`)
        } else if (deleteResult.recycled) {
          log('info', `Recycled local source: ${job.filename}`)
        } else {
          log('warn', `Deleted local source outright (recycle bin refused: ${deleteResult.reason}): ${job.filename}`)
        }
      }

      // mirror_clean: also prune empty ancestor directories on the local watch
      // tree, unless the connection opts to keep its folder structure (e.g. a
      // download client still expects the folders to exist). Gated on the same
      // real-transfer condition as the unlink above: a skip left the file in
      // place, so its directory is not ours to prune.
      if (!result?.skipped && shouldPruneEmptyDirs(conn)) {
        await removeEmptyDirs(conn.localFolder, job.srcPath, log)
      }
    } catch (err) {
      // A cancelled job stays cancelled whatever its aborted transfer reports;
      // in particular a network error from it never puts it back to PENDING.
      const current = queue.listJobs().find((candidate) => candidate.id === job.id)
      if (current?.status === STATUS.ERROR) {
        emit('cancelled', { jobId: job.id, job: current, afterTransfer: true })
        log('info', `Cancelled transfer ended: ${job.filename} (${err.message})`)
        return
      }
      if (isNetworkError(err)) {
        requeueAfterNetworkFailure(job, err)
        return
      }
      const errorAt    = Date.now()
      const friendly   = friendlyError(err)
      const connName   = conn?.name ?? job.connectionId?.slice(0, 8) ?? '?'
      const remoteBase = job.remoteDest ?? conn?.sftp?.remotePath ?? conn?.smb?.remotePath ?? '?'
      const remotePath = remoteBase !== '?'
        ? `${remoteBase}/${job.relPath ?? job.filename}`.replace(/\/+/g, '/')
        : '?'
      markError(job, friendly, errorAt)
      notify('Transfer failed', `${job.filename}: ${friendly}`)
      log('error', `Failed: ${job.filename} [${connName}] src=${job.srcPath} → ${remotePath} — ${err.message}`)
      activity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: friendly, nav: null })
      if (friendly === AUTH_FAILED) failPendingAfterRejectedLogin(job, connName, errorAt)
    } finally {
      inFlight = null
      inFlightJobId = null
    }
  }

  // A rejected login fails every job still waiting on that connection: trying
  // the same wrong password once per file can get the PC banned by the NAS.
  // One notification and activity entry (the failed job's) speak for all of
  // them; each row shows the error. A job queued later tries again.
  function failPendingAfterRejectedLogin(job, connName, errorAt) {
    const waiting = queue.listJobs().filter((candidate) =>
      candidate.status === STATUS.PENDING && candidate.connectionId === job.connectionId && candidate.id !== job.id)
    for (const pending of waiting) markError(pending, AUTH_FAILED, errorAt)
    if (waiting.length > 0) {
      log('error', `Login rejected by ${connName}: failed ${waiting.length} more queued job(s) without trying them.`)
    }
  }

  // Puts the job back at PENDING (the next attempt resumes the same target path)
  // and holds the queue for a growing pause. An interrupt asked for on purpose
  // clears the pause itself, so it retries straight away.
  function requeueAfterNetworkFailure(job, err) {
    const interrupted = err?.code === 'ABORT_ERR'
    if (!interrupted) {
      networkFailures += 1
      retryAt = Date.now() + Math.min(RETRY_BASE_MS * 2 ** (networkFailures - 1), RETRY_MAX_MS)
    }
    queue.updateJob(job.id, { status: STATUS.PENDING, progress: 0 })
    emit('requeued', { job: { ...job, status: STATUS.PENDING, progress: 0 } })
    const wait = interrupted ? 'now' : `in ${Math.round((retryAt - Date.now()) / 1000)} s`
    log('warn', `Connection lost during ${job.filename}, will retry ${wait}: ${err.message}`)
  }

  function makeProgressHandler(job) {
    let lastSentAt = 0

    return (bytesTransferred, totalBytes) => {
      const progress = totalBytes > 0 ? bytesTransferred / totalBytes : 0
      queue.updateJob(job.id, { progress })

      const now = Date.now()
      const isFinal = bytesTransferred >= totalBytes
      if (!isFinal && now - lastSentAt < PROGRESS_THROTTLE_MS) return
      lastSentAt = now

      emit('progress', {
        jobId: job.id,
        percent: Math.round(progress * 100),
        bytesTransferred,
        totalBytes,
      })
    }
  }

  function markTransferring(job) {
    queue.updateJob(job.id, { status: STATUS.TRANSFERRING, progress: 0 })
    emit('started', { job: { ...job, status: STATUS.TRANSFERRING, progress: 0 } })
  }

  // Returns false when the job was cancelled while the transfer was in flight:
  // the store's terminal status is respected (not overwritten with DONE) and
  // the renderer is told the job's real current state so it converges instead
  // of being stranded on the last progress tick it received.
  function markDone(job, event, landedName) {
    const current = queue.listJobs().find((candidate) => candidate.id === job.id)
    if (current?.status === STATUS.ERROR) {
      emit('cancelled', { jobId: job.id, job: current, afterTransfer: true })
      return false
    }
    queue.updateJob(job.id, { status: STATUS.DONE, progress: 1 })
    const doneJob = { ...job, status: STATUS.DONE, progress: 1 }
    emit(event, event === 'done' ? { job: doneJob, landedName } : { job: doneJob })
    return true
  }

  function markError(job, errorMsg, errorAt = Date.now(), event = 'failed') {
    queue.updateJob(job.id, { status: STATUS.ERROR, errorMsg, errorAt })
    const failedJob = { ...job, status: STATUS.ERROR, errorMsg, errorAt }
    emit(event, { job: failedJob, message: errorMsg })
  }

  return { start, stop, isRunning, pause, resume, interrupt, cancel, on }
}
