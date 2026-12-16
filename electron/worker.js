import { getNextPending, updateJob, listJobs, STATUS } from './queue.js'
import { getConfig } from './config.js'
import { sendToRenderer, notify } from './ipc-bridge.js'
import { log } from './logger.js'
import { pushActivity } from './activity.js'
import { describeActivity, failureTitle } from './activity-format.js'
import { shouldPruneEmptyDirs, deletesLocalAfterUpload } from './folder-mode.js'
import { deleteLocalFile } from './local-delete.js'

// Remote directory a job's file lands in (for the upload activity's nav target).
// Same base the backends write to: a drag-and-drop job lands under the folder
// it was dropped on, a watched file under the connection's remote root.
function uploadDestDir(conn, job) {
  const base = job.remoteDest ?? conn?.sftp?.remotePath ?? conn?.smb?.remotePath ?? ''
  const full = `${base}/${job.relPath ?? job.filename}`.replace(/\/+/g, '/')
  return full.slice(0, full.lastIndexOf('/')) || '/'
}

// ---------------------------------------------------------------------------
// Worker state
// ---------------------------------------------------------------------------
let timer        = null   // setInterval handle
let isProcessing = false  // mutex — prevents overlapping transfers
let paused       = false  // when true, tick skips dequeuing (in-flight job still finishes)
let inFlight     = null   // AbortController of the transfer running now
let retryAt      = 0      // no dequeuing before this time, after a network failure
let networkFailures = 0   // consecutive network failures, for the backoff

const POLL_INTERVAL_MS = 800   // how often to check for new jobs when idle

// A transfer the network cut off waits before the queue tries again: 5 s,
// doubling up to a minute, so a NAS that is down is not dialled every tick.
const RETRY_BASE_MS = 5_000
const RETRY_MAX_MS  = 60_000

// Errors that mean the connection went away, not that the job is wrong: the
// PC slept, the network dropped, the NAS rebooted, or the transfer was
// interrupted on purpose (see interruptTransfer).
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

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/**
 * Idempotent — safe to call multiple times.
 * Starts the worker poll loop if it isn't already running.
 */
export function ensureWorkerRunning() {
  if (timer) return
  timer = setInterval(tick, POLL_INTERVAL_MS)
  log('info', 'Transfer worker started.')
}

/** Stop the worker poll loop (used on app quit / watcher stop). */
export function stopWorker() {
  if (timer) {
    clearInterval(timer)
    timer = null
  }
  log('info', 'Transfer worker stopped.')
}

/** Returns true if the worker poll loop is currently active. */
export function isWorkerRunning() {
  return timer !== null
}

/** Prevent the worker from dequeuing new jobs. In-flight job finishes normally. */
export function pauseWorker() {
  paused = true
  log('info', 'Transfer worker paused.')
}

/** Allow the worker to resume dequeuing. */
export function resumeWorker() {
  paused = false
  log('info', 'Transfer worker resumed.')
}

/**
 * Abort the transfer in flight (it goes back in the queue) and retry without
 * waiting out the backoff. Used after the PC wakes, when the connection the
 * transfer was using is gone even if nothing has noticed yet.
 */
export function interruptTransfer(reason) {
  retryAt = 0
  networkFailures = 0
  if (!inFlight) return
  log('warn', `Interrupting the transfer in flight: ${reason}`)
  inFlight.abort()
}

// ---------------------------------------------------------------------------
// Internal poll tick
// ---------------------------------------------------------------------------

async function tick() {
  // Skip if a transfer is already in flight
  if (isProcessing) return
  if (paused) return
  if (Date.now() < retryAt) return

  const job = getNextPending()
  if (!job) return

  isProcessing = true
  try {
    await processJob(job)
  } catch (err) {
    // Unexpected error in the worker itself (not a backend error)
    log('error', `Worker crash on job ${job.id.slice(0, 8)}: ${err.message}`)
    markError(job, `Unexpected worker error: ${err.message}`)
  } finally {
    isProcessing = false
  }
}

// ---------------------------------------------------------------------------
// Job processing
// ---------------------------------------------------------------------------

async function processJob(job) {
  log('info', `Transferring: ${job.filename} [${job.connectionId?.slice(0, 8) ?? '?'}]`)

  markTransferring(job)

  const cfg = getConfig()
  const conn = resolveConnection(cfg, job.connectionId)
  if (!conn) {
    markError(job, 'Connection not found or deleted.')
    return
  }

  let backend
  try {
    backend = await buildBackend(conn)
  } catch (err) {
    markError(job, `Backend init failed: ${err.message}`)
    return
  }

  inFlight = new AbortController()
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
      onUploadStart: (targetRelPath) => updateJob(job.id, { targetRelPath }),
    })

    if (result?.conflict) {
      const conflictMsg = 'Already exists on remote — local file kept'
      markError(job, conflictMsg)
      notify('Transfer failed', `${job.filename}: ${conflictMsg}`)
      log('warn', `Duplicate name on remote (not uploaded): ${job.filename} [${conn.name ?? job.connectionId?.slice(0, 8)}]`)
      pushActivity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: conflictMsg, nav: null })
      return
    }

    networkFailures = 0
    markDone(job)

    // markDone already declined to overwrite a terminal ERROR status above,
    // meaning the job was cancelled while this transfer was still running.
    // Bytes already written to the remote stay there (no mid-transfer abort),
    // but the local source must survive: skip the completion notification,
    // activity entry, local-source unlink, and empty-dir prune below.
    const cancelledInFlight = listJobs().find((j) => j.id === job.id)?.status === STATUS.ERROR
    if (cancelledInFlight) {
      log('warn', `Local source kept: transfer for ${job.filename} was cancelled while in flight.`)
      return
    }

    if (result?.skipped) {
      log('info', `Skipped (already on remote): ${job.filename}`)
    } else {
      // A renamed upload landed under "name (n).ext" — report that name.
      const landedName = result?.renamedTo?.split('/').pop() ?? job.filename
      notify('Transfer complete', landedName)
      log('info', `Done: ${job.filename}${landedName !== job.filename ? ` (as ${landedName})` : ''}`)
      const { title, detail, nav } = describeActivity('upload', { name: landedName, destDir: uploadDestDir(conn, job) })
      pushActivity({ type: 'upload', level: 'info', connectionId: job.connectionId, title, detail, nav })
    }

    // Delete the local source file when the connection is a delete-local flow
    // (move operation, or mirror_clean's copy-then-clean-local).
    // A skipped transfer moved nothing this run, so it must never delete the
    // source — the remote copy was not written by us and may be a stale stub.
    // NOTE: mirror_clean NEVER touches remote files — it only cleans the local side.
    const shouldDeleteLocal = !result?.skipped && deletesLocalAfterUpload(conn)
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
      await removeEmptyDirs(conn.localFolder, job.srcPath)
    }
  } catch (err) {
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
    pushActivity({ type: 'upload', level: 'error', connectionId: job.connectionId, title: failureTitle('upload'), detail: friendly, nav: null })
  } finally {
    inFlight = null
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
  updateJob(job.id, { status: STATUS.PENDING, progress: 0 })
  sendToRenderer('queue:updated', { type: 'updated', job: { ...job, status: STATUS.PENDING, progress: 0 } })
  const wait = interrupted ? 'now' : `in ${Math.round((retryAt - Date.now()) / 1000)} s`
  log('warn', `Connection lost during ${job.filename}, will retry ${wait}: ${err.message}`)
}

// ---------------------------------------------------------------------------
// Progress handler factory
// ---------------------------------------------------------------------------

const PROGRESS_THROTTLE_MS = 100

function makeProgressHandler(job) {
  let lastSentAt = 0

  return (bytesTransferred, totalBytes) => {
    const progress = totalBytes > 0 ? bytesTransferred / totalBytes : 0
    updateJob(job.id, { progress })

    const now = Date.now()
    const isFinal = bytesTransferred >= totalBytes
    if (!isFinal && now - lastSentAt < PROGRESS_THROTTLE_MS) return
    lastSentAt = now

    sendToRenderer('transfer:progress', {
      jobId: job.id,
      percent: Math.round(progress * 100),
      bytesTransferred,
      totalBytes,
    })
  }
}

// ---------------------------------------------------------------------------
// Status helpers — update DB and push to renderer atomically
// ---------------------------------------------------------------------------

function markTransferring(job) {
  updateJob(job.id, { status: STATUS.TRANSFERRING, progress: 0 })
  sendToRenderer('queue:updated', {
    type: 'updated',
    job: { ...job, status: STATUS.TRANSFERRING, progress: 0 },
  })
}

function markDone(job) {
  // If the job was cancelled while the transfer was in flight, respect the
  // cancel: do not overwrite the store's terminal status with DONE, but still
  // tell the renderer the job's real current state so it converges instead
  // of being stranded on the last progress tick it received.
  const current = listJobs().find((j) => j.id === job.id)
  if (current?.status === STATUS.ERROR) {
    sendToRenderer('queue:updated', { type: 'updated', job: current })
    return
  }
  updateJob(job.id, { status: STATUS.DONE, progress: 1 })
  sendToRenderer('queue:updated', {
    type: 'updated',
    job: { ...job, status: STATUS.DONE, progress: 1 },
  })
}

function friendlyError(err) {
  const msg = err.message ?? String(err)
  if (err.code === 'ENOENT' || msg.startsWith('ENOENT')) return 'Source file not found'
  if (msg === 'No such file') return 'Remote path not found'
  if (err.code === 'ECONNREFUSED' || msg.includes('ECONNREFUSED')) return 'Connection refused'
  if (err.code === 'ETIMEDOUT' || msg.includes('timed out') || msg.includes('ETIMEDOUT')) return 'Connection timed out'
  if (msg.toLowerCase().includes('authentication failed') || msg.includes('All configured authentication methods failed')) return 'Authentication failed'
  if (msg.includes('Permission denied')) return 'Permission denied'
  return msg.length > 60 ? msg.slice(0, 57) + '\u2026' : msg
}

function markError(job, errorMsg, errorAt = Date.now()) {
  updateJob(job.id, { status: STATUS.ERROR, errorMsg, errorAt })
  sendToRenderer('queue:updated', {
    type: 'updated',
    job: { ...job, status: STATUS.ERROR, errorMsg, errorAt },
  })
}

// ---------------------------------------------------------------------------
// Connection resolver — looks up a connection by id from the config
// ---------------------------------------------------------------------------

function resolveConnection(cfg, connectionId) {
  if (!connectionId) return null
  return (cfg.connections ?? []).find((c) => c.id === connectionId) ?? null
}

// ---------------------------------------------------------------------------
// Backend factory
// ---------------------------------------------------------------------------

async function buildBackend(conn) {
  switch (conn.type) {
    case 'sftp': {
      const { createSftpBackend } = await import('./backends/sftp.js')
      return createSftpBackend(conn.sftp)
    }
    case 'smb': {
      const { createSmbBackend } = await import('./backends/smb.js')
      return createSmbBackend(conn.smb)
    }
    default:
      throw new Error(`Unknown connection type: "${conn.type}"`)
  }
}

// ---------------------------------------------------------------------------
// mirror_clean helper — remove empty ancestor dirs up to watchRoot
// ---------------------------------------------------------------------------

async function removeEmptyDirs(watchRoot, filePath) {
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
