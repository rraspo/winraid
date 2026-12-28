// Test adapter for the transfer-engine contract suite (contract.test.js).
//
// It builds an engine from the code that exists today (worker.js, the SFTP
// backend and queue.js, with the Electron shell and the SSH link faked) and
// exposes the interface the engine module is meant to have:
//
//   { start, stop, pause, resume, interrupt, enqueue, cancel, on }
//
// plus test-only helpers (events, jobs, until, drain, advanceTime, quit, ...).
//
// When the engine moves behind electron/transfer/, THIS file is repointed at
// the new module; contract.test.js does not change. Everything that knows about
// today's internals (module paths, mocks, the queue:updated message shape, the
// log line that marks a skip) lives here and nowhere else.

import { vi } from 'vitest'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, statSync, existsSync, utimesSync } from 'fs'
import { unlink } from 'fs/promises'
import { tmpdir } from 'os'
import { join, dirname } from 'path'

const POLL_MS = 800
const SKIPPED_LOG = 'Skipped (already on remote)'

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
    mkdirCalls: [],
    putCalls: [],           // { local, remote, size } per upload started
    setstatCalls: [],
    connectError: null,     // an Error (or (cfg) => Error|null) thrown by connection attempts while set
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
  const lastStatus = new Map()
  let pendingDone = null
  let lastCompleteBody = null
  let skippedLogged = false

  function emit(type, payload) {
    const event = { type, ...payload }
    events.push(event)
    for (const fn of emitter.get(type) ?? []) fn(event)
  }

  function flushDone() {
    if (!pendingDone) return
    const { job } = pendingDone
    pendingDone = null
    if (skippedLogged) emit('skipped', { jobId: job.id })
    else emit('done', { jobId: job.id, landedName: lastCompleteBody ?? job.filename })
    skippedLogged = false
    lastCompleteBody = null
  }

  function onSend(channel, payload) {
    if (channel === 'transfer:progress') {
      emit('progress', {
        jobId: payload.jobId, percent: payload.percent,
        bytesTransferred: payload.bytesTransferred, totalBytes: payload.totalBytes,
      })
      return
    }
    if (channel !== 'queue:updated' || payload.type !== 'updated') return
    const job = payload.job
    const previous = lastStatus.get(job.id)
    lastStatus.set(job.id, job.status)
    if (job.status === 'TRANSFERRING') emit('started', { jobId: job.id })
    else if (job.status === 'PENDING') emit('requeued', { jobId: job.id })
    else if (job.status === 'DONE') {
      pendingDone = { job }
      queueMicrotask(flushDone)
    } else if (job.status === 'ERROR' && previous !== 'ERROR') {
      if (job.errorMsg === 'Already exists on remote \u2014 local file kept') emit('conflict', { jobId: job.id, message: job.errorMsg })
      else emit('failed', { jobId: job.id, message: job.errorMsg })
    }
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
  vi.doMock('../logger.js', () => ({
    log: (level, message) => {
      logs.push({ level, message })
      if (message.startsWith(SKIPPED_LOG)) skippedLogged = true
    },
  }))
  vi.doMock('../ipc-bridge.js', () => ({
    init: () => {},
    sendToRenderer: onSend,
    notify: (title, body) => {
      notifications.push({ title, body })
      if (title === 'Transfer complete') lastCompleteBody = body
    },
  }))
  vi.doMock('../activity.js', () => ({ pushActivity: (entry) => activity.push(entry) }))
  vi.doMock('../config.js', () => ({ getConfig: () => config, setConfig: () => {} }))
  vi.doMock('../ssh-connection.js', async (importOriginal) => {
    const actual = await importOriginal()
    const sftp = createFakeSftp(nas)
    return {
      ...actual,
      createSshConnection: async (cfg, connectOptions) => {
        nas.connects.push({ cfg, options: connectOptions, at: Date.now() })
        const failure = typeof nas.connectError === 'function' ? nas.connectError(cfg) : nas.connectError
        if (failure) throw failure
        return {
          sftp: (cb) => cb(null, sftp),
          end: () => { nas.connectEnds += 1 },
        }
      },
    }
  })

  if (!vi.isFakeTimers()) vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })

  const queue = await import('../queue.js')
  const worker = await import('../worker.js')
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

  let retired = false
  const engine = {
    root, watchDir, dataDir, nas, config, events, notifications, activity, logs,

    // --- the engine interface -------------------------------------------
    start: () => worker.ensureWorkerRunning(),
    stop: () => worker.stopWorker(),
    pause: () => worker.pauseWorker(),
    resume: () => worker.resumeWorker(),
    interrupt: (reason = 'test') => worker.interruptTransfer(reason),
    on(type, fn) {
      if (!emitter.has(type)) emitter.set(type, [])
      emitter.get(type).push(fn)
    },
    enqueue(srcPath, { connectionId = config.connections[0]?.id, relPath, remoteDest, targetRelPath } = {}) {
      const id = queue.enqueue(srcPath, { connectionId, relPath, remoteDest })
      if (targetRelPath) queue.updateJob(id, { targetRelPath })
      return id
    },

    // The user pressing Cancel on a queue row (the handler lives in the
    // composition root today; it only talks to the queue store).
    cancel(jobId) {
      const job = queue.listJobs().find((candidate) => candidate.id === jobId)
      if (!job) return { ok: false }
      if (job.status === 'PENDING') {
        queue.updateJob(jobId, { status: 'ERROR', errorMsg: 'Cancelled' })
        queue.removeJob(jobId)
      } else if (job.status === 'TRANSFERRING') {
        queue.updateJob(jobId, { status: 'ERROR', errorMsg: 'Cancelled' })
        lastStatus.set(jobId, 'ERROR')
        emit('cancelled', { jobId })
      }
      return { ok: true }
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
      worker.stopWorker()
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
