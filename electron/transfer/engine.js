import { shouldPruneEmptyDirs, deletesLocalAfterUpload } from '../folder-mode.js'
import { describeActivity, failureTitle } from '../activity-format.js'
import { deleteLocalFile } from '../local-delete.js'
import { createConnectionPool } from './connection-pool.js'
import { transferConcurrency } from './concurrency.js'

// The remote files a job may write: the path it is for and the one it
// resolved to (a "name (n)" duplicate). Keys include the server, so two
// configured connections pointing at the same share also never write one file
// at once, and are lower-cased because an SMB share is case-insensitive;
// over-matching only makes two jobs take turns.
function remoteTargets(conn, job) {
  const base = job.remoteDest ?? conn?.sftp?.remotePath ?? conn?.smb?.remotePath ?? ''
  const server = conn?.sftp
    ? `sftp:${conn.sftp.host}:${conn.sftp.port || 22}`
    : conn?.smb ? `smb:${conn.smb.host}:${conn.smb.share}` : `id:${job.connectionId}`
  return [job.relPath ?? job.filename, job.targetRelPath]
    .filter((rel) => rel != null)
    .map((rel) => remoteTargetKey(server, base, rel))
}

function remoteTargetKey(server, base, rel) {
  const path = `${base}/${rel}`.replace(/\\/g, '/').replace(/\/+/g, '/')
  return `${server}\0${path}`.toLowerCase()
}

// Remote directory a job's file lands in (for the upload activity's nav target).
// Same base the backends write to: a drag-and-drop job lands under the folder
// it was dropped on, a watched file under the connection's remote root.
function uploadDestDir(conn, job) {
  const base = job.remoteDest ?? conn?.sftp?.remotePath ?? conn?.smb?.remotePath ?? ''
  const full = `${base}/${job.relPath ?? job.filename}`.replace(/\/+/g, '/')
  return full.slice(0, full.lastIndexOf('/')) || '/'
}

// Jobs start the moment a slot frees or one is queued; this poll is only the
// fallback that notices a backoff running out and closes idle connections.
const POLL_INTERVAL_MS = 800

// A transfer the network cut off makes its configured connection wait before
// trying again: 5 s, doubling up to a minute, so a NAS that is down is not
// dialled every tick.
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
 * The transfer engine: drains the queue, running up to transferConcurrency
 * jobs at once through the backends, and reports what happened as events. It
 * owns scheduling, retry and backoff, the delete-local follow-up and
 * cancellation; it knows nothing about Electron. Everything it touches is
 * injected.
 *
 * @param {object}   deps
 * @param {object}   deps.queue          queue store: getNextPending(accept), onPending(listener), updateJob,
 *                                       listJobs, removeJob, STATUS
 * @param {Function} deps.getConnection  (connectionId) => connection config | null
 * @param {Function} [deps.getConcurrency] () => the transferConcurrency setting, read each time a slot frees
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
export function createTransferEngine({ queue, getConnection, getConcurrency = () => undefined, createBackend, notify, activity, log }) {
  const { STATUS } = queue
  const listeners = new Map()

  let timer          = null   // setInterval handle of the fallback poll
  let unsubscribe    = null   // stops listening for newly pending jobs
  let paused         = false  // no new job starts; the running ones finish
  let drainScheduled = false

  // The jobs running now: jobId -> { job, controller, targets, outage,
  // loginReported }.
  const running = new Map()

  // Per configured connection: { failures, retryAt, outage }. A network
  // failure holds every job of that connection until retryAt; the others go
  // on. `outage` counts the failures that set a wait: a job started before the
  // latest one carried the same outage down with it and does not count again,
  // so N workers losing one link wait 5 s, not 5 s * 2^(N-1).
  const backoff = new Map()
  const backoffOf = (connectionId) => {
    if (!backoff.has(connectionId)) backoff.set(connectionId, { failures: 0, retryAt: 0, outage: 0 })
    return backoff.get(connectionId)
  }

  // What finished since the engine was last idle, for one desktop
  // notification per batch instead of a toast per file: a 1,000-file folder
  // must not raise 1,000 toasts. A batch of one reads as it always has.
  const outcome = { completed: [], failed: [] }
  function notifyOutcome() {
    const { completed, failed } = outcome
    if (completed.length === 1) notify('Transfer complete', completed[0])
    else if (completed.length > 1) notify('Transfer complete', `${completed.length} files transferred`)
    if (failed.length === 1) notify('Transfer failed', failed[0])
    else if (failed.length > 1) notify('Transfer failed', `${failed.length} files failed`)
    outcome.completed = []
    outcome.failed = []
  }

  // SSH connections kept open between jobs, one per configured connection,
  // shared by that connection's running jobs. Closed after 30 s without a job
  // (checked on every poll), on stop(), and on interrupt().
  const connections = createConnectionPool()

  function emit(event, payload) {
    for (const listener of [...(listeners.get(event) ?? [])]) listener(payload)
  }

  function on(event, listener) {
    if (!listeners.has(event)) listeners.set(event, new Set())
    listeners.get(event).add(listener)
    return () => listeners.get(event)?.delete(listener)
  }

  /** Idempotent: starts draining the queue if it isn't already. */
  function start() {
    if (timer) return
    timer = setInterval(tick, POLL_INTERVAL_MS)
    unsubscribe = queue.onPending(wake)
    log('info', 'Transfer worker started.')
    wake()
  }

  /**
   * Stops draining (app quit / watcher stop) and closes the engine's
   * connections. Transfers already running finish; their connection closes
   * when the last of them does.
   */
  function stop() {
    if (timer) {
      clearInterval(timer)
      timer = null
    }
    unsubscribe?.()
    unsubscribe = null
    connections.closeAll()
    log('info', 'Transfer worker stopped.')
  }

  const isRunning = () => timer !== null

  /** Prevents starting new jobs. The running ones finish normally. */
  function pause() {
    paused = true
    log('info', 'Transfer worker paused.')
  }

  function resume() {
    paused = false
    log('info', 'Transfer worker resumed.')
    wake()
  }

  /**
   * Aborts every running transfer (they go back in the queue) and retries
   * without waiting out any backoff. Used after the PC wakes, when the
   * connections the transfers were using are gone even if nothing has
   * noticed yet.
   */
  function interrupt(reason) {
    backoff.clear()
    // Idle connections opened before the sleep are as dead as the busy ones;
    // handing one to the next job would stall it until keepalives give up.
    // They are reopened on demand.
    connections.closeAll()
    if (running.size > 0) {
      log('warn', `Interrupting ${running.size} transfer(s) in flight: ${reason}`)
      for (const slot of running.values()) slot.controller.abort()
    }
    wake()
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
      const slot = running.get(jobId)
      if (slot) {
        log('info', `Aborting the cancelled transfer of ${job.filename}`)
        slot.controller.abort()
      }
    }
    return { ok: true }
  }

  function tick() {
    const closed = connections.closeIdle()
    if (closed > 0) log('info', `Closed ${closed} idle transfer connection(s).`)
    drain()
  }

  // Deferred to a microtask: a caller that queues a job and then updates it
  // (a resumed target path) in the same breath must finish before it starts.
  function wake() {
    if (drainScheduled) return
    drainScheduled = true
    queueMicrotask(() => {
      drainScheduled = false
      drain()
    })
  }

  // Fills every free slot with the oldest job that may start now.
  // Once nothing is running and nothing more can start, the batch is over and
  // its notification goes out.
  function drain() {
    if (timer && !paused) {
      const now = Date.now()
      while (running.size < transferConcurrency(getConcurrency())) {
        const job = queue.getNextPending((candidate) => mayStart(candidate, now))
        if (!job) break
        run(job)
      }
    }
    if (running.size === 0) notifyOutcome()
  }

  // A job waits while its connection backs off, or while a running job may
  // write the same remote file (two writers would interleave their bytes).
  function mayStart(job, now) {
    if (running.has(job.id)) return false
    if ((backoff.get(job.connectionId)?.retryAt ?? 0) > now) return false
    const targets = remoteTargets(getConnection(job.connectionId), job)
    for (const slot of running.values()) {
      if (slot.targets.some((target) => targets.includes(target))) return false
    }
    return true
  }

  function run(job) {
    const slot = {
      job,
      controller: new AbortController(),
      targets: remoteTargets(getConnection(job.connectionId), job),
      outage: backoffOf(job.connectionId).outage,
      loginReported: false,
    }
    running.set(job.id, slot)
    processJob(job, slot)
      .catch((err) => {
        // Unexpected error in the engine itself (not a backend error)
        log('error', `Worker crash on job ${job.id.slice(0, 8)}: ${err.message}`)
        markError(job, `Unexpected worker error: ${err.message}`)
      })
      .finally(() => {
        running.delete(job.id)
        wake()
      })
  }

  async function processJob(job, slot) {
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

    try {
      const result = await backend.transfer(job, makeProgressHandler(job), {
        signal: slot.controller.signal,
        // Delete-local connections must never skip past or overwrite a remote
        // file this job did not write — the local source is about to be destroyed.
        protectPreexisting: deletesLocalAfterUpload(conn),
        renameDuplicates:   !!conn.renameDuplicates,
        // The backend commits its resolved target (possibly a "name (n)"
        // duplicate) before the first byte, so a retry resumes the same path
        // instead of treating its own partial upload as a foreign duplicate.
        onUploadStart: (targetRelPath) => {
          queue.updateJob(job.id, { targetRelPath })
          slot.targets.push(...remoteTargets(conn, { ...job, targetRelPath }))
        },
      })

      if (result?.conflict) {
        const conflictMsg = 'Already exists on remote — local file kept'
        markError(job, conflictMsg, undefined, 'conflict')
        outcome.failed.push(`${job.filename}: ${conflictMsg}`)
        log('warn', `Duplicate name on remote (not uploaded): ${job.filename} [${conn.name ?? job.connectionId?.slice(0, 8)}]`)
        activity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: conflictMsg, nav: null })
        return
      }

      backoffOf(job.connectionId).failures = 0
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
        outcome.completed.push(landedName)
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
        requeueAfterNetworkFailure(job, slot, err)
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
      log('error', `Failed: ${job.filename} [${connName}] src=${job.srcPath} → ${remotePath} — ${err.message}`)
      // Jobs that were running beside one whose login was rejected fail on the
      // same rejection; that job's notification already spoke for them.
      if (friendly === AUTH_FAILED && slot.loginReported) return
      outcome.failed.push(`${job.filename}: ${friendly}`)
      activity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: friendly, nav: null })
      if (friendly === AUTH_FAILED) failPendingAfterRejectedLogin(job, connName, errorAt)
    }
  }

  // A rejected login fails every job still waiting on that connection: trying
  // the same wrong password once per file can get the PC banned by the NAS.
  // One notification and activity entry (the failed job's) speak for all of
  // them, including the jobs running beside it; each row shows the error. A
  // job queued later tries again.
  function failPendingAfterRejectedLogin(job, connName, errorAt) {
    for (const slot of running.values()) {
      if (slot.job.connectionId === job.connectionId) slot.loginReported = true
    }
    const waiting = queue.listJobs().filter((candidate) =>
      candidate.status === STATUS.PENDING && candidate.connectionId === job.connectionId && candidate.id !== job.id)
    for (const pending of waiting) markError(pending, AUTH_FAILED, errorAt)
    if (waiting.length > 0) {
      log('error', `Login rejected by ${connName}: failed ${waiting.length} more queued job(s) without trying them.`)
    }
  }

  // Puts the job back at PENDING (the next attempt resumes the same target path)
  // and holds its connection's jobs for a growing pause. An interrupt asked
  // for on purpose (this engine aborted the transfer) clears the pause itself,
  // so it retries straight away; an abort the link reported is an outage.
  function requeueAfterNetworkFailure(job, slot, err) {
    const interrupted = slot.controller.signal.aborted
    const state = backoffOf(job.connectionId)
    if (!interrupted && slot.outage === state.outage) {
      state.outage += 1
      state.failures += 1
      state.retryAt = Date.now() + Math.min(RETRY_BASE_MS * 2 ** (state.failures - 1), RETRY_MAX_MS)
    }
    queue.updateJob(job.id, { status: STATUS.PENDING, progress: 0 })
    emit('requeued', { job: { ...job, status: STATUS.PENDING, progress: 0 } })
    const wait = interrupted || state.retryAt <= Date.now() ? 'now' : `in ${Math.round((state.retryAt - Date.now()) / 1000)} s`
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
