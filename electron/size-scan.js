import { execWithTimeout } from './exec-helpers.js'
import { createLimiter } from './limiter.js'
import { createLatestRunRegistry } from './latest-run.js'
import { sizeCommand, parseSizeKb, isMountPoint, toolForPath, levelEntry, scanErrorMessage } from './size-tools.js'

// Names skipped during size scans (NAS metadata that inflates/clutters sizes).
const SIZE_IGNORE = new Set(['@eaDir', '#recycle', '.@__thumb'])

// Every size command on a connection shares one pooled SSH client, and sshd
// refuses channels past MaxSessions (10 by default) — the SFTP channel,
// browsing, overlapping scans and drills all count. One limiter per
// connection keeps sizing under that ceiling however many scans overlap.
const SIZE_SLOTS = 4

// List immediate children of dirPath with type + (file) size, via SFTP readdir.
function readChildren(sftp, dirPath) {
  return new Promise((resolve, reject) => {
    sftp.readdir(dirPath, (err, list) => {
      if (err) return reject(err)
      const base = dirPath.replace(/\/+$/, '')
      const out = []
      for (const e of list ?? []) {
        const name = e.filename
        if (!name || name.startsWith('.') || SIZE_IGNORE.has(name)) continue
        const mode = e.attrs?.mode ?? 0
        const isDir = (mode & 0o170000) === 0o040000
        out.push({
          name,
          path: `${base}/${name}`,
          type: isDir ? 'dir' : 'file',
          sizeBytes: e.attrs?.size ?? 0,
        })
      }
      resolve(out)
    })
  })
}

// Recursive size (KB) of a single path using the detected tool, or null when
// sizing failed: a command that errors, or output that is not a size (a
// failed folder must never read as an empty one). If a fast tool's output does
// not parse, fall back to du so results stay correct. A non-zero exit that
// still printed a total (du reports unreadable subfolders that way) is kept.
async function sizeOne(client, tool, path, log) {
  try {
    let result = await execWithTimeout(client, sizeCommand(tool, path), 300_000)
    let kb = parseSizeKb(tool, result.stdout)
    if (kb == null && tool !== 'du') {
      result = await execWithTimeout(client, sizeCommand('du', path), 300_000)
      kb = parseSizeKb('du', result.stdout)
    }
    if (kb == null) {
      const reason = (result.stderr || '').trim() || (result.code ? `exit code ${result.code}` : 'unreadable output')
      log('warn', `[size-scan] size failed: ${path} — ${reason}`)
    }
    return kb
  } catch (err) {
    log('warn', `[size-scan] size failed: ${path} — ${err?.message ?? err}`)
    return null
  }
}

/**
 * The folder-size scan behind remote:size-scan, remote:size-scan-subtree and
 * remote:size-cancel. Everything it touches outside this file is injected so
 * the scan runs without Electron or a real SSH connection.
 *
 * deps: getConnConfig(id), getPoolEntry(id) -> { sftp, client } | null,
 * touch(id), detectTool(id, client), readMounts(client), send(channel,
 * payload), log(level, message), validateRemotePath(path).
 */
export function createSizeScanner(deps) {
  const { getConnConfig, getPoolEntry, touch, detectTool, readMounts, send, log, validateRemotePath } = deps

  const scans = createLatestRunRegistry()
  const limiters = new Map()

  function limiterFor(connId) {
    if (!limiters.has(connId)) limiters.set(connId, createLimiter(SIZE_SLOTS))
    return limiters.get(connId)
  }

  /**
   * Scan ONE directory level and stream results: list children immediately
   * (files sized from the listing, directories pending at 0), then size each
   * subdirectory with the detected tool through the connection's limiter,
   * emitting each as it resolves. A subdirectory that is another filesystem's
   * mount point is reported with status 'mount' and not walked; one whose
   * sizing fails is reported with status 'failed'. The renderer upserts by
   * path so sizes fill in live. Returns the child count for this level.
   */
  async function scanLevel({ client, sftp, connectionId, dirPath, tool, mounts, isCancelled, isActive, onProgress }) {
    let children
    try {
      children = await readChildren(sftp, dirPath)
    } catch (err) {
      throw new Error(scanErrorMessage(dirPath, err?.message ?? err))
    }
    if (isCancelled?.()) return 0

    const isForeignMount = (child) => child.type === 'dir' && isMountPoint(child.path, mounts)

    if (isActive?.() !== false) {
      send('size:level', {
        connectionId,
        parentPath: dirPath,
        entries: children.map((c) => levelEntry(c, mounts)),
      })
    }
    onProgress?.(dirPath, children.length)

    const limiter = limiterFor(connectionId)
    const dirs = children.filter((c) => c.type === 'dir' && !isForeignMount(c))
    await Promise.all(dirs.map((dir) => limiter.run(async () => {
      if (isCancelled?.()) return
      touch(connectionId)
      const sizeKb = await sizeOne(client, toolForPath(tool, dir.path, mounts), dir.path, log)
      if (isCancelled?.()) return
      if (isActive?.() !== false) {
        send('size:level', {
          connectionId,
          parentPath: dirPath,
          entries: [sizeKb == null
            ? { name: dir.name, path: dir.path, type: 'dir', sizeKb: 0, status: 'failed' }
            : { name: dir.name, path: dir.path, type: 'dir', sizeKb }],
        })
      }
      onProgress?.(dir.path, children.length)
    })))

    return children.length
  }

  async function scan(connectionId) {
    let scanState = null
    try {
      if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
      const conn = await getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Size scan only available for SFTP connections' }

      const poolEntry = await getPoolEntry(connectionId)
      touch(connectionId)
      if (!poolEntry?.sftp) {
        send('size:error', { connectionId, error: 'Connection unavailable' })
        return { ok: false, error: 'Connection unavailable' }
      }
      const { sftp } = poolEntry

      scanState = scans.begin(connectionId)
      const isActive = () => scans.isCurrent(connectionId, scanState)
      const isCancelled = () => scanState.cancelled

      const rootPath  = (conn.sftp?.remotePath || '/').replace(/\/+$/, '') || '/'
      const startTime = Date.now()
      const tool = await detectTool(connectionId, poolEntry.client)
      const mounts = await readMounts(poolEntry.client)

      // Liveness heartbeat so the renderer's no-progress watchdog measures
      // "still working" rather than "level completed".
      let lastCount = 0
      let lastPath  = rootPath
      const keepAlive = setInterval(() => {
        touch(connectionId)
        if (isActive() && !isCancelled()) {
          send('size:progress', { connectionId, path: lastPath, count: lastCount, elapsedMs: Date.now() - startTime })
        }
      }, 10_000)

      try {
        const totalFolders = await scanLevel({
          client: poolEntry.client,
          sftp,
          connectionId,
          dirPath: rootPath,
          tool,
          mounts,
          isCancelled,
          isActive,
          onProgress: (path, count) => {
            lastCount = count
            lastPath  = path
            send('size:progress', { connectionId, path, count, elapsedMs: Date.now() - startTime })
          },
        })

        if (!scanState.cancelled && isActive()) {
          send('size:done', { connectionId, totalFolders, elapsedMs: Date.now() - startTime })
        }
      } finally {
        clearInterval(keepAlive)
      }

      scans.release(connectionId, scanState)
      return { ok: true }
    } catch (err) {
      // A superseded scan's failure is not the current scan's: it must neither
      // unregister the newer scan nor put an error on the view.
      const superseded = scanState && !scans.isCurrent(connectionId, scanState)
      if (scanState) scans.release(connectionId, scanState)
      if (!superseded) send('size:error', { connectionId, error: err.message })
      log('error', `Size scan failed [${connectionId}]: ${err.message}`)
      return { ok: false, error: err.message }
    }
  }

  // On-demand drill: scans a single subtree without touching the existing
  // scan state, so the renderer can lazily expand a node the user just
  // clicked. The size:level events merge into the existing tree on the
  // renderer side via the parentPath key. No size:done is emitted —
  // the renderer is already in RESULTS phase.
  async function scanSubtree(connectionId, subRoot) {
    try {
      if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false, error: 'Invalid connectionId' }
      if (typeof subRoot !== 'string' || !subRoot.trim()) return { ok: false, error: 'Invalid subRoot' }
      if (!validateRemotePath(subRoot)) return { ok: false, error: 'Invalid remote path' }
      const conn = await getConnConfig(connectionId)
      if (!conn) return { ok: false, error: 'Connection not found' }
      if (conn.type !== 'sftp') return { ok: false, error: 'Only SFTP supported' }

      const poolEntry = await getPoolEntry(connectionId)
      touch(connectionId)
      if (!poolEntry?.sftp) return { ok: false, error: 'Connection unavailable' }

      const tool = await detectTool(connectionId, poolEntry.client)
      const mounts = await readMounts(poolEntry.client)
      const keepAlive = setInterval(() => touch(connectionId), 10_000)
      try {
        await scanLevel({
          client: poolEntry.client,
          sftp: poolEntry.sftp,
          connectionId,
          dirPath: subRoot.replace(/\/+$/, '') || '/',
          tool,
          mounts,
          isCancelled: () => false,
        })
      } finally {
        clearInterval(keepAlive)
      }
      return { ok: true }
    } catch (err) {
      log('error', `[size-scan-subtree] failed: ${err.message}`)
      return { ok: false, error: err.message }
    }
  }

  function cancel(connectionId) {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false }
    scans.cancel(connectionId)
    return { ok: true }
  }

  return { scan, scanSubtree, cancel }
}
