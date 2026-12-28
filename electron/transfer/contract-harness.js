// Test adapter for the transfer-engine contract suite (contract.test.js).
//
// It builds the engine from createTransferEngine (engine.js) with the real
// queue store and the real SFTP backend, the Electron shell and the SSH link
// faked, and exposes the engine interface:
//
//   { start, stop, pause, resume, interrupt, enqueue, cancel, on }
//
// plus test-only helpers (events, jobs, until, drain, advanceTime, quit, ...).
//
// Everything that knows how the engine is built (module paths, mocks, the
// injected dependencies) lives here and nowhere else; contract.test.js only
// sees the interface.

import { vi } from 'vitest'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, statSync, existsSync, utimesSync } from 'fs'
import { unlink } from 'fs/promises'
import { tmpdir } from 'os'
import { join, dirname } from 'path'

const POLL_MS = 800

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

function sftpError(message, code) {
  return Object.assign(new Error(message), { code })
}

// ---------------------------------------------------------------------------
// Fake NAS: an in-memory SFTP server plus failure injection
// ---------------------------------------------------------------------------

export function createFakeNas() {
  const nas = {
    entries: new Map(),     // remote path -> { dir } | { size, mtime, atime }
    connects: [],           // { cfg, options, at } per connection attempt
    connectEnds: 0,
    openLinks: new Set(),   // SSH connections currently open (not ended, not dropped)
    // The NAS drops every open connection (sshd restarted, cable pulled).
    dropAll() { for (const link of [...nas.openLinks]) link.dropByServer() },
    mkdirCalls: [],
    putCalls: [],           // { local, remote, size } per upload started
    setstatCalls: [],
    setstatError: null,
    trashRefused: false,    // the recycle bin refuses, forcing an outright unlink
    trashed: [],
    putScript: [],          // one behaviour per upload, consumed in order
    seedFile(path, size) { nas.entries.set(path, { size, mtime: 0, atime: 0 }) },
    seedDir(path) { nas.entries.set(path, { dir: true }) },
    file(path) { return nas.entries.get(path) },
    has(path) { return nas.entries.has(path) },
    // Make the next upload block until released; release lets it complete.
    holdNext() {
      let release
      const gate = new Promise((resolve) => { release = resolve })
      nas.putScript.push(async (ctx) => { ctx.step(Math.floor(ctx.size / 2)); await gate; ctx.complete() })
      return { release }
    },
    // Next upload writes `bytes` then fails with `error` (a dropped link, a full disk).
    failNext(error, { bytes = 0 } = {}) {
      nas.putScript.push(async (ctx) => {
        if (bytes > 0) { ctx.writePartial(bytes); ctx.step(bytes) }
        throw error
      })
    },
    // Next upload runs the given behaviour (ctx) => Promise.
    scriptNext(behaviour) { nas.putScript.push(behaviour) },
  }
  // A NAS that stops accepting connections (unreachable, sshd down, network
  // gone) does not keep serving the links it already had: setting
  // connectError drops them, so an open link cannot carry on as if nothing
  // happened while every new connection attempt fails. The value is an Error
  // (or (cfg) => Error|null) thrown by connection attempts while set.
  let connectError = null
  Object.defineProperty(nas, 'connectError', {
    enumerable: true,
    get: () => connectError,
    set(value) {
      connectError = value
      if (value) nas.dropAll()
    },
  })
  return nas
}

function createFakeSftp(nas) {
  return {
    stat(path, cb) {
      const entry = nas.entries.get(path)
      if (!entry) return cb(sftpError('No such file', 2))
      cb(null, { size: entry.size ?? 0, mtime: entry.mtime ?? 0, isDirectory: () => !!entry.dir })
    },
    mkdir(path, cb) {
      nas.mkdirCalls.push(path)
      if (nas.entries.has(path)) return cb(sftpError('Failure', 4))
      nas.entries.set(path, { dir: true })
      cb(null)
    },
    fastPut(local, remote, opts, cb) {
      const size = statSync(local).size
      nas.putCalls.push({ local, remote, size })
      const ctx = {
        local, remote, size,
        step: (bytes) => opts.step?.(bytes, 0, size),
        writePartial: (bytes) => nas.entries.set(remote, { size: bytes, mtime: 0, atime: 0 }),
        complete() {
          ctx.step(Math.floor(size / 2))
          nas.entries.set(remote, { size, mtime: 0, atime: 0 })
          ctx.step(size)
        },
      }
      const behaviour = nas.putScript.shift() ?? (async (c) => c.complete())
      Promise.resolve().then(() => behaviour(ctx)).then(() => cb(null), (err) => cb(err))
    },
    setstat(path, attrs, cb) {
      if (nas.setstatError) return cb(nas.setstatError)
      nas.setstatCalls.push({ path, ...attrs })
      const entry = nas.entries.get(path)
      if (entry) { entry.mtime = attrs.mtime; entry.atime = attrs.atime }
      cb(null)
    },
  }
}

// ---------------------------------------------------------------------------
// Engine factory
// ---------------------------------------------------------------------------

export const NAS_CONNECTION = {
  id: 'conn-1',
  type: 'sftp',
  name: 'Atlas',
  localFolder: '',
  sftp: { host: 'nas.local', port: 22, username: 'user', password: 'secret', remotePath: '/mnt/user/media' },
}

/**
 * @param {{ connection?: object, connections?: object[], _reuse?: object }} [options]
 *   connection: overrides merged onto the default NAS connection (operation,
 *   folderMode, renameDuplicates, keepEmptyDirs, ...).
 */
export async function createEngine(options = {}) {
  const reuse = options._reuse
  const root = reuse?.root ?? mkdtempSync(join(tmpdir(), 'winraid-contract-'))
  const dataDir = join(root, 'userData')
  const watchDir = join(root, 'watch')
  mkdirSync(dataDir, { recursive: true })
  mkdirSync(watchDir, { recursive: true })
  const nas = reuse?.nas ?? createFakeNas()
  const config = reuse?.config ?? {
    connections: options.connections ?? [{ ...NAS_CONNECTION, localFolder: watchDir, ...options.connection }],
  }

  const emitter = new Map()
  const events = []
  const notifications = []
  const activity = []
  const logs = []
  const quitHandlers = []
  function record(type, payload) {
    const event = { type, ...payload }
    events.push(event)
    for (const fn of emitter.get(type) ?? []) fn(event)
  }

  vi.resetModules()
  vi.doMock('electron', () => ({
    app: { getPath: () => dataDir, on: (name, fn) => { if (name === 'before-quit') quitHandlers.push(fn) } },
    shell: {
      trashItem: async (path) => {
        if (nas.trashRefused) throw new Error('recycle bin unavailable')
        nas.trashed.push(path)
        await unlink(path)
      },
    },
    Notification: class { static isSupported() { return false } },
  }))
  vi.doMock('../logger.js', () => ({ log: () => {} }))
  vi.doMock('../ssh-connection.js', async (importOriginal) => {
    const actual = await importOriginal()
    const sftp = createFakeSftp(nas)
    return {
      ...actual,
      createSshConnection: async (cfg, connectOptions) => {
        nas.connects.push({ cfg, options: connectOptions, at: Date.now() })
        const failure = typeof nas.connectError === 'function' ? nas.connectError(cfg) : nas.connectError
        if (failure) throw failure
        // Shaped like an ssh2 Client: end() closes it and emits 'end' then
        // 'close'; the server dropping it emits 'close' alone.
        const listeners = new Map()
        let open = true
        const emit = (name, ...args) => { for (const fn of listeners.get(name) ?? []) fn(...args) }
        const link = {
          sftp: (cb) => (open ? cb(null, sftp) : cb(sftpError('Not connected'))),
          end: () => {
            nas.connectEnds += 1
            if (!open) return
            open = false
            nas.openLinks.delete(link)
            emit('end')
            emit('close')
          },
          on(name, fn) {
            if (!listeners.has(name)) listeners.set(name, [])
            listeners.get(name).push(fn)
            return link
          },
          once(name, fn) {
            const wrapped = (...args) => { link.off(name, wrapped); fn(...args) }
            return link.on(name, wrapped)
          },
          off(name, fn) {
            listeners.set(name, (listeners.get(name) ?? []).filter((candidate) => candidate !== fn))
            return link
          },
          removeListener(name, fn) { return link.off(name, fn) },
          dropByServer() {
            if (!open) return
            open = false
            nas.openLinks.delete(link)
            emit('close')
          },
        }
        nas.openLinks.add(link)
        return link
      },
    }
  })

  if (!vi.isFakeTimers()) vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })

  const queue = await import('../queue.js')
  const { createTransferEngine } = await import('./engine.js')
  const { createBackend } = await import('./create-backend.js')
  const sshConnection = await import('../ssh-connection.js')
  await import('../backends/sftp.js') // loaded lazily by the engine; warm so the first job is not slowed by it

  // Note: today the poll loop is driven by an 800 ms interval. A different
  // scheduler only has to make advanceTime() move it forward.
  const advanceTime = async (ms) => { await vi.advanceTimersByTimeAsync(ms) }

  async function settled(predicate) {
    for (let attempt = 0; attempt < 10; attempt++) {
      if (await predicate()) return true
      await sleep(10)
    }
    return false
  }

  const transfer = createTransferEngine({
    queue,
    getConnection: (connectionId) => config.connections.find((connection) => connection.id === connectionId) ?? null,
    // The transfers-at-once setting, read live (config.transferConcurrency).
    getConcurrency: () => config.transferConcurrency,
    createBackend,
    notify: (title, body) => notifications.push({ title, body }),
    activity: (entry) => activity.push(entry),
    log: (level, message) => logs.push({ level, message }),
  })
  for (const type of ['started', 'done', 'skipped', 'conflict', 'failed', 'requeued']) {
    transfer.on(type, ({ job, landedName, message }) => {
      const event = { jobId: job.id }
      if (type === 'done') event.landedName = landedName
      if (message !== undefined) event.message = message
      record(type, event)
    })
  }
  transfer.on('progress', (progress) => record('progress', progress))
  // A cancel of a pending row removes it silently; a running one is reported once.
  transfer.on('cancelled', ({ jobId, removed, afterTransfer }) => {
    if (!removed && !afterTransfer) record('cancelled', { jobId })
  })

  let retired = false
  const engine = {
    root, watchDir, dataDir, nas, config, events, notifications, activity, logs,

    // --- the engine interface -------------------------------------------
    start: () => transfer.start(),
    stop: () => transfer.stop(),
    pause: () => transfer.pause(),
    resume: () => transfer.resume(),
    interrupt: (reason = 'test') => transfer.interrupt(reason),
    cancel: (jobId) => transfer.cancel(jobId),
    on(type, fn) {
      if (!emitter.has(type)) emitter.set(type, [])
      emitter.get(type).push(fn)
    },
    enqueue(srcPath, { connectionId = config.connections[0]?.id, relPath, remoteDest, targetRelPath } = {}) {
      const id = queue.enqueue(srcPath, { connectionId, relPath, remoteDest })
      if (targetRelPath) queue.updateJob(id, { targetRelPath })
      return id
    },

    // --- test helpers ----------------------------------------------------
    jobs: () => queue.listJobs(),
    job: (id) => queue.listJobs().find((candidate) => candidate.id === id),
    eventsOf: (type) => events.filter((event) => event.type === type),
    advanceTime,
    sshConfigFor: (cfg) => sshConnection.getConnConfig(cfg),

    localFile(relPath, contents = 'x'.repeat(1000), { mtime } = {}) {
      const path = join(watchDir, relPath)
      mkdirSync(dirname(path), { recursive: true })
      writeFileSync(path, contents)
      if (mtime) utimesSync(path, mtime, mtime)
      return path
    },
    localExists: (path) => existsSync(path),

    // Advance one poll at a time until the predicate holds.
    async until(predicate, { polls = 40, label = 'condition' } = {}) {
      for (let poll = 0; poll < polls; poll++) {
        if (await settled(predicate)) return
        await advanceTime(POLL_MS)
      }
      throw new Error(`Timed out waiting for ${label}; jobs: ${JSON.stringify(queue.listJobs().map((j) => [j.filename, j.status, j.errorMsg]))}`)
    },
    // Every job reached DONE or ERROR, and the post-transfer cleanup ran.
    async drain(options = {}) {
      await engine.until(
        () => queue.listJobs().every((job) => job.status === 'DONE' || job.status === 'ERROR'),
        { label: 'all jobs terminal', ...options },
      )
      await sleep(60)
    },
    // Let in-flight work run for a while without waiting for any condition.
    async runFor(ms) {
      for (let elapsed = 0; elapsed < ms; elapsed += POLL_MS) {
        await advanceTime(Math.min(POLL_MS, ms - elapsed))
        await sleep(10)
      }
      await sleep(40)
    },

    // The app quitting: the queue store flushes, the engine stops.
    quit() {
      retired = true
      for (const handler of quitHandlers) handler()
      transfer.stop()
    },
    // Quit and come back up on the same data directory, NAS and config.
    async restart() {
      engine.quit()
      return createEngine({ _reuse: { root, nas, config } })
    },
    dispose() {
      if (!retired) engine.quit() // flush the debounced queue write before the directory goes

      vi.useRealTimers()
      rmSync(root, { recursive: true, force: true })
    },
  }
  return engine
}
