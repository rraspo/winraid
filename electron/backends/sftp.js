import { stat } from 'fs/promises'
import { posix } from 'path'
import { createHash } from 'crypto'
import { EventEmitter } from 'events'
import { log } from '../logger.js'
import { setSftpTimestamps } from '../sftp-helpers.js'
import { createSshConnection } from '../ssh-connection.js'
import { findAvailableRelPath } from '../duplicate-names.js'

// ---------------------------------------------------------------------------
// Factory
// ---------------------------------------------------------------------------

/**
 * @param {{ host, port, username, password, keyPath, remotePath }} cfg
 * @param {{ pool: ReturnType<import('../transfer/connection-pool.js').createConnectionPool>, key: string }} connection
 *   the transfer engine's connection pool and the configured connection's id:
 *   every job of that connection runs over the one SSH connection the pool keeps
 * @returns {{ transfer(job, onProgress, opts): Promise<object> }}
 */
export function createSftpBackend(cfg, { pool, key }) {
  return { transfer: (job, onProgress, opts) => transfer(cfg, pool, key, job, onProgress, opts) }
}

// ---------------------------------------------------------------------------
// Transfer entry point
// ---------------------------------------------------------------------------

/**
 * @param {object} job
 * @param {(bytes: number, total: number) => void} onProgress
 * @param {{
 *   protectPreexisting?: boolean,  // delete-local connection: never skip past or overwrite a remote file this job didn't write
 *   renameDuplicates?: boolean,    // resolve name conflicts as "name (n).ext" instead of reporting them
 *   onUploadStart?: (targetRelPath: string) => void|Promise<void>,  // called with the final rel path before the first byte is written
 *   signal?: AbortSignal,          // aborting discards the connection and rejects with code ABORT_ERR
 * }} [opts]
 * @returns {Promise<{ skipped?: true, conflict?: true, renamedTo?: string }>}
 */
async function transfer(cfg, pool, key, job, onProgress, opts = {}) {
  const { signal } = opts
  if (signal?.aborted) throw interruptedError()
  const lease = await pool.acquire(key, connectionSignature(cfg), async () => {
    // pinHostKeys: false — this runs in the transfer worker, which must not
    // write the config (see createSshConnection). A key already pinned by the
    // main process is still enforced here.
    const client = await createSshConnection(cfg, { readyTimeout: 10_000, pinHostKeys: false })
    // One line per SSH connection, so a log shows how many a batch needed.
    log('info', `SFTP connection opened for transfers: ${cfg.host}:${cfg.port || 22}`)
    return { client, openSession: (onLost) => openTransferChannel(client, onLost) }
  })

  // Discarding the lease closes this job's SFTP channel, which is what
  // unblocks an upload stuck on it; the race makes the transfer reject even if
  // ssh2 never reports the close. An aborted SFTP write leaves the channel in
  // an unknown state, so it is never handed to another job. The connection
  // itself stays for the jobs running beside this one.
  let onAbort
  const aborted = new Promise((_resolve, reject) => {
    onAbort = () => { lease.discard(); reject(interruptedError()) }
    signal?.addEventListener('abort', onAbort, { once: true })
  })
  aborted.catch(() => {})

  try {
    if (signal?.aborted) onAbort()
    // lease.lost: the connection closed under the job. A pending SFTP request
    // is not always failed by ssh2 when that happens, so without this race
    // the job could wait for a reply forever.
    const result = await Promise.race([aborted, lease.lost, uploadJob(cfg, job, onProgress, opts, lease.session, lease.shared.knownDirs ??= new Set())])
    lease.release()
    return result
  } catch (err) {
    if (leavesConnectionUsable(err, job)) lease.release()
    else lease.retire()
    throw err
  } finally {
    signal?.removeEventListener('abort', onAbort)
  }
}

// A status reply from the SFTP server (numeric code: no such file, permission
// denied, failure) or an error reading the local source leaves the link as it
// was. Anything else may mean the link itself broke, so no new job gets it;
// the jobs already on it run until they end, and it closes after the last.
function leavesConnectionUsable(err, job) {
  return typeof err?.code === 'number' || (err?.path != null && err.path === job.srcPath)
}

// Changes whenever a setting that shapes the SSH login changes, so an edited
// connection never keeps running over a link opened with the old settings.
function connectionSignature(cfg) {
  return createHash('sha256')
    .update(JSON.stringify([cfg.host, cfg.port || 22, cfg.username, cfg.password ?? '', cfg.keyPath ?? '']))
    .digest('hex')
}

function interruptedError() {
  return Object.assign(new Error('Transfer interrupted'), { code: 'ABORT_ERR' })
}

// knownDirs: remote folders this SSH connection has already seen or created,
// so a batch into one folder probes it once instead of once per file.
async function uploadJob(cfg, job, onProgress, opts, sftp, knownDirs) {
  const remoteBase = job.remoteDest ?? cfg.remotePath
  // A persisted targetRelPath means this job already began an upload there —
  // whatever sits at that path is ours to resume, not a foreign duplicate.
  const attempted = job.targetRelPath != null
  let targetRel   = job.targetRelPath ?? job.relPath
  let remotePath  = buildRemotePath(remoteBase, targetRel)

  log('info', `SFTP checking remote: ${remotePath}`)
  let remoteStat = null
  try {
    remoteStat = await sftpStat(sftp, remotePath)
  } catch {
    // Absent (or unreadable) remote — proceed with upload
  }

  if (remoteStat) {
    if (attempted || !opts.protectPreexisting) {
      // Skip only when the remote already holds a same-size copy. Existence
      // alone is not proof of a completed transfer: a truncated leftover from
      // an aborted run would otherwise count as done. Size equality is the
      // integrity rule (no checksum — we own both ends and never partial-resume).
      let localSize = null
      try { localSize = (await stat(job.srcPath)).size } catch { /* upload() will surface ENOENT */ }
      if (localSize !== null && remoteStat.size === localSize) {
        log('info', `SFTP skip (already transferred): ${job.filename} → ${remotePath}`)
        return { skipped: true }
      }
      log('info', `SFTP size mismatch, re-uploading: ${job.filename} (local ${localSize} vs remote ${remoteStat.size})`)
    } else if (opts.renameDuplicates) {
      // Fresh job on a delete-local connection: the remote file is not ours,
      // regardless of size — land next to it under a free "name (n).ext".
      targetRel = await findAvailableRelPath(targetRel, async (rel) => {
        try { await sftpStat(sftp, buildRemotePath(remoteBase, rel)); return true } catch { return false }
      })
      remotePath = buildRemotePath(remoteBase, targetRel)
      log('info', `SFTP duplicate name, uploading as: ${targetRel}`)
    } else {
      log('info', `SFTP duplicate name conflict (not uploading): ${job.filename} → ${remotePath}`)
      return { conflict: true }
    }
  }

  await opts.onUploadStart?.(targetRel)
  const remoteDir = posix.dirname(remotePath)
  const dirWasKnown = knownDirs.has(remoteDir)
  await mkdirpRemote(sftp, remoteDir, knownDirs)
  try {
    await upload(sftp, job.srcPath, remotePath, onProgress)
  } catch (err) {
    // SFTP "no such file" on a folder taken from the cache: it was removed on
    // the NAS since this connection last saw it. Check the folders again and
    // try once more.
    if (!dirWasKnown || err?.code !== 2) throw err
    log('info', `SFTP folder gone since last seen, recreating: ${remoteDir}`)
    knownDirs.clear()
    await mkdirpRemote(sftp, remoteDir, knownDirs)
    await upload(sftp, job.srcPath, remotePath, onProgress)
  }

  log('info', `SFTP transfer complete: ${job.filename} → ${remotePath}`)
  return targetRel !== job.relPath ? { renamedTo: targetRel } : {}
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

// Opens one SFTP channel on a pooled connection for one job. A channel that
// ends on its own (the server's sftp subsystem exiting) reports it through
// onLost, so the job on it is requeued and the channel is not reused; the
// connection and the other jobs' channels are left alone. ssh2's channel is
// an EventEmitter; a plain channel object has no lifecycle of its own to
// follow.
function openTransferChannel(client, onLost) {
  return new Promise((resolve, reject) => {
    client.sftp((err, sftp) => {
      if (err) return reject(err)
      if (sftp instanceof EventEmitter) {
        const lost = () => onLost()
        sftp.once('end', lost)
        sftp.once('close', lost)
      }
      resolve({ session: sftp, close: () => sftp.end() })
    })
  })
}

// Resolves the client and an SFTP channel on it, for a one-off session.
async function connect(cfg) {
  const conn = await createSshConnection(cfg, { readyTimeout: 10_000, pinHostKeys: false })

  return new Promise((resolve, reject) => {
    conn.sftp((err, sftp) => {
      if (err) { conn.end(); return reject(err) }
      resolve({ client: conn, session: sftp })
    })
  })
}

// ---------------------------------------------------------------------------
// Remote mkdir -p
// ---------------------------------------------------------------------------

/**
 * Recursively create `remotePath` on the SFTP server.
 * Checks existence with stat first to avoid spurious errors.
 */
async function mkdirpRemote(sftp, remotePath, knownDirs) {
  // Already at root — nothing to do
  if (!remotePath || remotePath === '/') return
  if (knownDirs.has(remotePath)) return

  // If it already exists, we're done
  try {
    await sftpStat(sftp, remotePath)
    knownDirs.add(remotePath)
    return
  } catch {
    // Does not exist — fall through to create it
  }

  // Ensure parent exists first
  const parent = posix.dirname(remotePath)
  if (parent !== remotePath) {
    await mkdirpRemote(sftp, parent, knownDirs)
  }

  try {
    await sftpMkdir(sftp, remotePath)
  } catch (err) {
    // Race condition: another job or process created it between our stat and mkdir
    if (err.code !== 4 && err.code !== 11) throw err
  }
  knownDirs.add(remotePath)
}

// ---------------------------------------------------------------------------
// Upload with progress
// ---------------------------------------------------------------------------

async function upload(sftp, localPath, remotePath, onProgress) {
  // Read alongside the upload, not before it: the source's size and times are
  // only needed once bytes flow, and with several jobs running at once a
  // filesystem round-trip ahead of the write would let them reach the server
  // in an arbitrary order instead of the order they were started in.
  const localStatRead = stat(localPath)
  localStatRead.catch(() => {})

  await new Promise((resolve, reject) => {
    sftp.fastPut(localPath, remotePath, {
      // ssh2's fastPut step callback: (totalTransferred, chunkSize, totalSize)
      step: (transferred, _chunk, total) => {
        onProgress(transferred, total)
      },
      // Increase concurrency for LAN transfers — default 64 is conservative
      concurrency: 8,
      chunkSize: 256 * 1024,  // 256 KB chunks
    }, (err) => {
      if (err) reject(err)
      else resolve()
    })
  })

  // Preserve source file timestamps on the remote — fastPut otherwise leaves
  // the remote file with the server's "now" as mtime/atime.
  try {
    const localStat = await localStatRead
    await setSftpTimestamps(sftp, remotePath, {
      atimeMs: localStat.atimeMs,
      mtimeMs: localStat.mtimeMs,
    })
  } catch (err) {
    log('warn', `SFTP setstat (timestamps) failed for ${remotePath}: ${err?.message ?? err}`)
  }
}

// ---------------------------------------------------------------------------
// Promisified ssh2 SFTP helpers
// ---------------------------------------------------------------------------


function sftpStat(sftp, remotePath) {
  return new Promise((resolve, reject) => {
    sftp.stat(remotePath, (err, stats) => err ? reject(err) : resolve(stats))
  })
}

function sftpMkdir(sftp, remotePath) {
  return new Promise((resolve, reject) => {
    sftp.mkdir(remotePath, (err) => {
      if (err) reject(err)
      else resolve()
    })
  })
}

// ---------------------------------------------------------------------------
// Remote existence check — reusable session for batch lookups
// ---------------------------------------------------------------------------

/**
 * Open a persistent SFTP session for batch file-existence checks.
 * Call .exists(relPath) to check a single file, .close() when done.
 *
 * @param {{ host, port, username, password, keyPath, remotePath }} cfg
 * @returns {Promise<{ exists(relPath: string): Promise<boolean>, close(): void }>}
 */
export async function openRemoteChecker(cfg) {
  const base = cfg.remotePath.replace(/\\/g, '/')
  const { client: conn, session: sftp } = await connect(cfg)
  return {
    async exists(relPath) {
      const full = posix.join(base, relPath.replace(/\\/g, '/'))
      try {
        await sftpStat(sftp, full)
        return true
      } catch {
        return false
      }
    },
    close() { conn.end() },
  }
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

function buildRemotePath(remoteBase, relPath) {
  // Normalize to forward slashes and collapse duplicates
  return posix.join(remoteBase.replace(/\\/g, '/'), relPath.replace(/\\/g, '/'))
}
