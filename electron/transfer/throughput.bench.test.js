// @vitest-environment node
//
// Throughput benchmark for the transfer engine as the app wires it
// (createAppTransferEngine): the real queue store, config, activity feed,
// IPC bridge and SFTP backend, with the SSH link faked by an SFTP server that
// answers every request after about 1 ms. Skipped unless WINRAID_BENCH=1:
//
//   WINRAID_BENCH=1 npx vitest run electron/transfer/throughput.bench.test.js
//
// WINRAID_BENCH_FILES (default 1000) sets the batch size;
// WINRAID_BENCH_RENDERER=none leaves the modelled views out. The renderer is
// modelled, not run: on every queue:updated the main process answers the
// queue:list / queue:stats requests the mounted views make in response, which
// is where a busy queue costs main-thread time. RENDERER_MODEL below mirrors
// what the views do today; keep it in step with them.
//
// It measures main-process CPU and scheduling, not the network or Windows
// (toast notifications, console, antivirus); the numbers are for comparing
// one build with another on the same machine.

import { describe, it, expect, vi } from 'vitest'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, statSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'

const FILES = Number(process.env.WINRAID_BENCH_FILES ?? 1000)
const LATENCY_MS = 1

// What the mounted views ask main for when queue:updated arrives, each at most
// once per refreshDelayMs (0 = on every message):
//  - Queue view: refetches the list on 'added' and on any type it does not
//    merge itself; merges 'updated' and 'removed' in place;
//  - Dashboard: refetches the list and the stats;
//  - Tray flyout: refetches the list.
const RENDERER_MODEL = {
  queueView: { refreshDelayMs: 250, stats: false, on: (payload) => payload.type !== 'updated' && payload.type !== 'removed' },
  dashboard: { refreshDelayMs: 250, stats: true, on: () => true },
  trayFlyout: { refreshDelayMs: 250, stats: false, on: () => true },
}

const later = (fn) => setTimeout(fn, LATENCY_MS)

function createSlowSftp(nas) {
  return {
    stat(path, cb) {
      nas.requests += 1
      later(() => {
        const entry = nas.entries.get(path)
        if (!entry) return cb(Object.assign(new Error('No such file'), { code: 2 }))
        cb(null, { size: entry.size ?? 0, mtime: 0, isDirectory: () => !!entry.dir })
      })
    },
    mkdir(path, cb) {
      nas.requests += 1
      later(() => {
        if (nas.entries.has(path)) return cb(Object.assign(new Error('Failure'), { code: 4 }))
        nas.entries.set(path, { dir: true })
        cb(null)
      })
    },
    // open, write, close: three round trips
    fastPut(local, remote, opts, cb) {
      nas.requests += 3
      const size = statSync(local).size
      later(() => later(() => {
        opts.step?.(size, size, size)
        later(() => { nas.entries.set(remote, { size }); cb(null) })
      }))
    },
    setstat(path, attrs, cb) {
      nas.requests += 1
      later(() => cb(null))
    },
    end() {},
  }
}

describe.skipIf(!process.env.WINRAID_BENCH)('transfer throughput (benchmark)', () => {
  it(`moves ${FILES} small files`, async () => {
    const root = mkdtempSync(join(tmpdir(), 'winraid-bench-'))
    const watchDir = join(root, 'watch')
    mkdirSync(watchDir, { recursive: true })
    const nas = { entries: new Map(), requests: 0, connects: 0 }
    const counts = { notifications: 0, logs: 0, ipc: 0, listServed: 0, listBytes: 0, activity: 0 }

    vi.resetModules()
    vi.doMock('electron', () => ({
      app: { getPath: () => join(root, 'userData'), on: () => {} },
      safeStorage: { isEncryptionAvailable: () => false },
      shell: { trashItem: async () => {} },
      Notification: class {
        static isSupported() { return true }
        show() { counts.notifications += 1 }
      },
    }))
    vi.doMock('../logger.js', () => ({ log: () => { counts.logs += 1 } }))
    vi.doMock('../ssh-connection.js', async (importOriginal) => {
      const actual = await importOriginal()
      const sftp = createSlowSftp(nas)
      return {
        ...actual,
        createSshConnection: async () => {
          nas.connects += 1
          const link = { sftp: (cb) => later(() => cb(null, sftp)), end() {}, on() { return link } }
          return link
        },
      }
    })

    const queue = await import('../queue.js')
    const { setConfig } = await import('../config.js')
    const bridge = await import('../ipc-bridge.js')
    const { initActivity, pushActivity } = await import('../activity.js')
    const { createAppTransferEngine } = await import('./app-engine.js')

    setConfig('connections', [{
      id: 'conn-1', type: 'sftp', name: 'Atlas', localFolder: watchDir,
      sftp: { host: 'nas.local', port: 22, username: 'user', password: 'secret', remotePath: '/mnt/user/media' },
    }])

    // The main process answering the views: queue:list serialises the whole
    // queue across IPC, which structuredClone stands in for.
    function serveList() {
      counts.listServed += 1
      counts.listBytes += JSON.stringify(structuredClone(queue.listJobs())).length
    }
    function serveStats() { structuredClone({ lifetimeCompleted: queue.getLifetimeCompleted() }) }
    // Same throttle as the views (src/utils/throttle.js): the first change at
    // once, the rest folded into one refresh when the interval ends.
    const pendingRefresh = new Map()
    const lastRefreshAt = new Map()
    function viewRefresh(name, { refreshDelayMs, stats }) {
      const run = () => {
        pendingRefresh.delete(name)
        lastRefreshAt.set(name, Date.now())
        serveList()
        if (stats) serveStats()
      }
      if (refreshDelayMs === 0) return setImmediate(run)
      if (pendingRefresh.has(name)) return
      const wait = (lastRefreshAt.get(name) ?? -Infinity) + refreshDelayMs - Date.now()
      pendingRefresh.set(name, setTimeout(run, Math.max(0, wait)))
    }
    bridge.init({
      webContents: {
        isDestroyed: () => false,
        send(channel, payload) {
          counts.ipc += 1
          structuredClone(payload)
          if (channel !== 'queue:updated' || process.env.WINRAID_BENCH_RENDERER === 'none') return
          for (const [name, view] of Object.entries(RENDERER_MODEL)) {
            if (view.on(payload)) viewRefresh(name, view)
          }
        },
      },
    })
    initActivity((channel, entry) => { counts.activity += 1; bridge.sendToRenderer(channel, entry) })
    void pushActivity

    for (let index = 0; index < FILES; index++) {
      const path = join(watchDir, `f${index}.bin`)
      writeFileSync(path, 'x'.repeat(128))
      queue.enqueue(path, { connectionId: 'conn-1', relPath: `batch/f${index}.bin` })
    }

    const engine = createAppTransferEngine()
    const startedAt = performance.now()
    const cpuBefore = process.cpuUsage()
    engine.start()
    while (!queue.listJobs().every((job) => job.status === 'DONE' || job.status === 'ERROR')) {
      await new Promise((resolve) => setTimeout(resolve, 5))
    }
    const elapsed = performance.now() - startedAt
    const cpu = process.cpuUsage(cpuBefore)
    engine.stop()

    const done = queue.listJobs().filter((job) => job.status === 'DONE').length
    console.log(JSON.stringify({
      files: FILES, done, seconds: +(elapsed / 1000).toFixed(2), filesPerSecond: Math.round(FILES / (elapsed / 1000)),
      cpuSeconds: +((cpu.user + cpu.system) / 1e6).toFixed(2), sftpRequests: nas.requests, connects: nas.connects, ...counts,
    }))
    for (const timer of pendingRefresh.values()) clearTimeout(timer)
    rmSync(root, { recursive: true, force: true })
    expect(done).toBe(FILES)
  }, 600_000)
})
