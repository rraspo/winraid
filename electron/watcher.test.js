// @vitest-environment node
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { join } from 'path'

// Characterization tests for electron/watcher.js: they pin what the watcher
// does today, quirks included, so the Rust watcher can be held to the same
// behaviour. No real filesystem and no real chokidar: chokidar.watch returns
// a fake emitter, stat/readdir answer from in-memory tables, and every wait
// runs on fake timers.
//
// Timing today: an fs event starts a 1500 ms debounce (restarted by every
// further event for the same path). When it fires the file is polled every
// 500 ms; the first poll only records a size, and the file is ready after
// three more polls return that same size. A file that never changes is
// therefore reported 1500 + 4 * 500 = 3500 ms after its last event.

const { fakeChokidar, fsTables, logCalls } = vi.hoisted(() => {
  const instances = []
  const fakeChokidar = {
    instances,
    watch: null, // assigned below, once vi is available
  }
  const fsTables = { sizes: new Map(), dirs: new Map(), statCalls: [] }
  const logCalls = []
  return { fakeChokidar, fsTables, logCalls }
})

vi.mock('chokidar', () => {
  const watch = vi.fn((folder, options) => {
    const handlers = {}
    const instance = {
      folder,
      options,
      handlers,
      closed: false,
      on(event, handler) { handlers[event] = handler; return instance },
      close: vi.fn(() => { instance.closed = true; return Promise.resolve() }),
      emit(event, arg) { handlers[event]?.(arg) },
    }
    fakeChokidar.instances.push(instance)
    return instance
  })
  fakeChokidar.watch = watch
  return { default: { watch } }
})

vi.mock('fs/promises', () => ({
  stat: vi.fn(async (path) => {
    fsTables.statCalls.push(path)
    const entry = fsTables.sizes.get(path)
    if (entry === undefined) {
      const err = new Error(`ENOENT: no such file or directory, stat '${path}'`)
      err.code = 'ENOENT'
      throw err
    }
    if (entry instanceof Error) throw entry
    if (Array.isArray(entry)) {
      // A scripted sequence: each poll consumes one value, the last one sticks.
      const next = entry.length > 1 ? entry.shift() : entry[0]
      if (next instanceof Error) throw next
      return { size: next }
    }
    return { size: entry }
  }),
  readdir: vi.fn(async (dir) => {
    const entries = fsTables.dirs.get(dir)
    if (entries === undefined) {
      const err = new Error(`ENOENT: no such file or directory, scandir '${dir}'`)
      err.code = 'ENOENT'
      throw err
    }
    if (entries instanceof Error) throw entries
    return entries
  }),
}))

vi.mock('./logger.js', () => ({
  log: (level, message) => { logCalls.push({ level, message }) },
}))

const ROOT = '/home/user/Videos'
const DEBOUNCE_MS = 1500
const POLL_MS = 500
const READY_AFTER_MS = DEBOUNCE_MS + 4 * POLL_MS // 3500

function fileEntry(name) {
  return { name, isFile: () => true, isDirectory: () => false }
}
function dirEntry(name) {
  return { name, isFile: () => false, isDirectory: () => true }
}
function otherEntry(name) {
  return { name, isFile: () => false, isDirectory: () => false }
}
function busyError(path) {
  const err = new Error(`EBUSY: resource busy or locked, stat '${path}'`)
  err.code = 'EBUSY'
  return err
}

let watcherModule
let ready
let statusCalls

async function load() {
  watcherModule = await import('./watcher.js')
  return watcherModule
}

function lastChokidar() {
  return fakeChokidar.instances[fakeChokidar.instances.length - 1]
}

async function startOn(id = 'c1', folder = ROOT) {
  const w = watcherModule
  w.startWatcher(id, folder, ready, (states) => statusCalls.push(states))
  // Let the initial scan's readdir settle.
  await vi.advanceTimersByTimeAsync(0)
  return lastChokidar()
}

function logged(level, fragment) {
  return logCalls.some((entry) => entry.level === level && entry.message.includes(fragment))
}

beforeEach(async () => {
  vi.useFakeTimers()
  vi.resetModules()
  fakeChokidar.instances.length = 0
  fakeChokidar.watch?.mockClear()
  fsTables.sizes.clear()
  fsTables.dirs.clear()
  fsTables.statCalls.length = 0
  fsTables.dirs.set(ROOT, [])
  logCalls.length = 0
  ready = vi.fn(async () => {})
  statusCalls = []
  await load()
})

afterEach(() => {
  watcherModule.stopAllWatchers()
  vi.useRealTimers()
})

// ---------------------------------------------------------------------------
// How chokidar is set up
// ---------------------------------------------------------------------------

describe('chokidar setup', () => {
  it('watches the folder persistently and skips chokidar\'s own initial add events', async () => {
    const instance = await startOn()
    expect(fakeChokidar.watch).toHaveBeenCalledTimes(1)
    expect(instance.folder).toBe(ROOT)
    expect(instance.options.persistent).toBe(true)
    expect(instance.options.ignoreInitial).toBe(true)
    expect(typeof instance.options.ignored).toBe('function')
  })

  it('subscribes to add, change, unlink, unlinkDir, addDir and error', async () => {
    const instance = await startOn()
    expect(Object.keys(instance.handlers).sort()).toEqual(
      ['add', 'addDir', 'change', 'error', 'unlink', 'unlinkDir'],
    )
  })
})

// ---------------------------------------------------------------------------
// Ignore rules (the watcher's own; extension filters live in watch-rules.js)
// ---------------------------------------------------------------------------

describe('ignore rules applied by the watcher', () => {
  it('ignores dotfiles, .tmp and .part files by their base name', async () => {
    const { options } = await startOn()
    expect(options.ignored(join(ROOT, '.hidden'))).toBe(true)
    expect(options.ignored(join(ROOT, 'movie.mkv.tmp'))).toBe(true)
    expect(options.ignored(join(ROOT, 'movie.mkv.part'))).toBe(true)
    expect(options.ignored(join(ROOT, 'sub', '.DS_Store'))).toBe(true)
  })

  it('ignores a dot-folder, so nothing under it is watched', async () => {
    const { options } = await startOn()
    expect(options.ignored(join(ROOT, '.git'))).toBe(true)
  })

  it('keeps ordinary files and folders, including names with a dot inside', async () => {
    const { options } = await startOn()
    expect(options.ignored(join(ROOT, 'movie.mkv'))).toBe(false)
    expect(options.ignored(join(ROOT, 'Season 1'))).toBe(false)
    expect(options.ignored(join(ROOT, 'a.tmp.mkv'))).toBe(false)
    expect(options.ignored(join(ROOT, 'notes.partial'))).toBe(false)
  })

  it('matches the suffixes case-sensitively: .TMP and .PART are not ignored', async () => {
    const { options } = await startOn()
    expect(options.ignored(join(ROOT, 'movie.TMP'))).toBe(false)
    expect(options.ignored(join(ROOT, 'movie.Part'))).toBe(false)
  })

  it('judges the watched folder itself by the same rule (a dot-named watch folder is ignored)', async () => {
    const dotRoot = '/home/user/.sync'
    fsTables.dirs.set(dotRoot, [])
    const { options } = await startOn('c1', dotRoot)
    expect(options.ignored(dotRoot)).toBe(true)
  })
})

// ---------------------------------------------------------------------------
// Debounce and stability
// ---------------------------------------------------------------------------

describe('a file is reported once it is stable', () => {
  it('reports an unchanging file 3500 ms after its add event, not before', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS - 1)
    expect(ready).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(1)
    expect(ready).toHaveBeenCalledTimes(1)
    expect(ready).toHaveBeenCalledWith(file, { isInitial: false })
  })

  it('does not touch the file at all during the debounce window', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + POLL_MS - 1)
    expect(fsTables.statCalls).toEqual([])
    await vi.advanceTimersByTimeAsync(1)
    expect(fsTables.statCalls).toEqual([file])
  })

  it('polls the size every 500 ms: four polls for a file that never changes', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS + 5000)
    expect(fsTables.statCalls).toEqual([file, file, file, file])
  })

  it('treats a change event exactly like an add event', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('change', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledWith(file, { isInitial: false })
  })

  it('does not report a growing file until its size has held for three further polls', async () => {
    const file = join(ROOT, 'big.mkv')
    // Polls at 2000, 2500, 3000, 3500, 4000, 4500, 5000, 5500 ms
    fsTables.sizes.set(file, [100, 200, 300, 400, 400, 400, 400])
    const instance = await startOn()

    instance.emit('add', file)
    // 400 first seen at 3500; held at 4000, 4500, 5000 -> ready at 5000
    await vi.advanceTimersByTimeAsync(4999)
    expect(ready).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(ready).toHaveBeenCalledTimes(1)
  })

  it('restarts the stable count when the size changes again after holding', async () => {
    const file = join(ROOT, 'big.mkv')
    // 2000:100 2500:100 3000:100 3500:150 4000:150 4500:150 5000:150
    fsTables.sizes.set(file, [100, 100, 100, 150])
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(4999)
    expect(ready).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(ready).toHaveBeenCalledTimes(1)
  })

  it('treats a zero-byte file like any other size (it is reported once stable)', async () => {
    const file = join(ROOT, 'empty.txt')
    fsTables.sizes.set(file, 0)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledWith(file, { isInitial: false })
  })

  it('logs each reported file at info level', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(logged('info', `File ready [c1]: ${file}`)).toBe(true)
  })
})

describe('debounce', () => {
  it('restarts the 1500 ms wait on every event for the same path and reports once', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(1000)
    instance.emit('change', file)
    await vi.advanceTimersByTimeAsync(1000)
    instance.emit('change', file)

    // 3500 ms after the last event, not after the first
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS - 1)
    expect(ready).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(ready).toHaveBeenCalledTimes(1)
  })

  it('debounces each path on its own', async () => {
    const first = join(ROOT, 'a.mkv')
    const second = join(ROOT, 'b.mkv')
    fsTables.sizes.set(first, 1)
    fsTables.sizes.set(second, 2)
    const instance = await startOn()

    instance.emit('add', first)
    await vi.advanceTimersByTimeAsync(1000)
    instance.emit('add', second)

    await vi.advanceTimersByTimeAsync(READY_AFTER_MS - 1000)
    expect(ready.mock.calls.map((call) => call[0])).toEqual([first])
    await vi.advanceTimersByTimeAsync(1000)
    expect(ready.mock.calls.map((call) => call[0])).toEqual([first, second])
  })

  it('does not report a file added and removed inside the debounce window', async () => {
    const file = join(ROOT, 'flash.mkv')
    fsTables.sizes.set(file, 10)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(200)
    fsTables.sizes.delete(file)
    instance.emit('unlink', file)

    await vi.advanceTimersByTimeAsync(READY_AFTER_MS + 5000)
    expect(ready).not.toHaveBeenCalled()
  })

  it('does not cancel the pending timer on unlink: the file is dropped only because its first poll finds it gone', async () => {
    const file = join(ROOT, 'flash.mkv')
    fsTables.sizes.set(file, 10)
    const instance = await startOn()

    instance.emit('add', file)
    fsTables.sizes.delete(file)
    instance.emit('unlink', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + POLL_MS)

    expect(fsTables.statCalls).toEqual([file])
    expect(logged('warn', `File gone before transfer: ${file}`)).toBe(true)
  })

  it('runs a second, parallel stability check when an event arrives after the debounce fired, and reports the file twice', async () => {
    const file = join(ROOT, 'slow.mkv')
    fsTables.sizes.set(file, 1000)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + 100) // first check is polling
    instance.emit('change', file)

    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + READY_AFTER_MS)
    expect(ready).toHaveBeenCalledTimes(2)
    expect(ready.mock.calls[0]).toEqual([file, { isInitial: false }])
    expect(ready.mock.calls[1]).toEqual([file, { isInitial: false }])
  })
})

// ---------------------------------------------------------------------------
// Files that disappear or cannot be read
// ---------------------------------------------------------------------------

describe('files that vanish or are busy', () => {
  it('drops a file deleted during stability polling, with a warning, and goes back to watching', async () => {
    const file = join(ROOT, 'gone.mkv')
    fsTables.sizes.set(file, [10, 10])
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + POLL_MS * 2)
    fsTables.sizes.delete(file)
    await vi.advanceTimersByTimeAsync(POLL_MS * 4)

    expect(ready).not.toHaveBeenCalled()
    expect(logged('warn', `File gone before transfer: ${file}`)).toBe(true)
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: true, folder: ROOT, state: 'watching', file: null,
    })
  })

  it('treats EBUSY on a poll the same as a deleted file: that file is dropped, not retried', async () => {
    const file = join(ROOT, 'locked.mkv')
    fsTables.sizes.set(file, [10, busyError(file), 10])
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS + 10000)

    expect(ready).not.toHaveBeenCalled()
    expect(fsTables.statCalls).toEqual([file, file])
    expect(logged('warn', `File gone before transfer: ${file}`)).toBe(true)
  })

  it('keeps watching after an EBUSY drop: the next event for that file is reported', async () => {
    const file = join(ROOT, 'locked.mkv')
    fsTables.sizes.set(file, [busyError(file), 10])
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).not.toHaveBeenCalled()
    expect(watcherModule.isWatching('c1')).toBe(true)

    instance.emit('change', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledTimes(1)
  })

  it('logs a chokidar error (EBUSY included) and keeps watching', async () => {
    const instance = await startOn()
    const err = busyError(join(ROOT, 'locked.mkv'))

    instance.emit('error', err)

    expect(logged('error', `Watcher [c1] error: ${err.message}`)).toBe(true)
    expect(watcherModule.isWatching('c1')).toBe(true)
    expect(instance.close).not.toHaveBeenCalled()

    const file = join(ROOT, 'after.mkv')
    fsTables.sizes.set(file, 5)
    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledWith(file, { isInitial: false })
  })

  it('logs a rejected file callback as an error and keeps reporting later files', async () => {
    const first = join(ROOT, 'a.mkv')
    const second = join(ROOT, 'b.mkv')
    fsTables.sizes.set(first, 1)
    fsTables.sizes.set(second, 2)
    ready.mockRejectedValueOnce(new Error('queue full'))
    const instance = await startOn()

    instance.emit('add', first)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(logged('error', `File detected callback failed [c1] ${first}: queue full`)).toBe(true)

    instance.emit('add', second)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledTimes(2)
  })
})

// ---------------------------------------------------------------------------
// The watch folder itself
// ---------------------------------------------------------------------------

describe('a missing or removed watch folder', () => {
  it('starts anyway on a folder that does not exist: the scan warns and the state still says watching', async () => {
    const missing = '/home/user/Gone'
    await startOn('c1', missing)

    expect(fakeChokidar.watch).toHaveBeenCalledWith(missing, expect.any(Object))
    expect(logged('warn', `Watcher [c1] cannot read dir ${missing}:`)).toBe(true)
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: true, folder: missing, state: 'watching', file: null,
    })
  })

  it('only logs when the watch folder is removed while running; the state still says watching', async () => {
    const instance = await startOn()

    instance.emit('unlinkDir', ROOT)

    expect(logged('info', `Directory deleted [c1]: ${ROOT}`)).toBe(true)
    expect(instance.close).not.toHaveBeenCalled()
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: true, folder: ROOT, state: 'watching', file: null,
    })
  })

  it('logs unlink, unlinkDir and addDir events without reporting anything', async () => {
    const instance = await startOn()

    instance.emit('unlink', join(ROOT, 'old.mkv'))
    instance.emit('unlinkDir', join(ROOT, 'Season 1'))
    instance.emit('addDir', join(ROOT, 'Season 2'))
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(logged('info', `File deleted [c1]: ${join(ROOT, 'old.mkv')}`)).toBe(true)
    expect(logged('info', `Directory deleted [c1]: ${join(ROOT, 'Season 1')}`)).toBe(true)
    expect(logged('info', `Directory created [c1]: ${join(ROOT, 'Season 2')}`)).toBe(true)
    expect(ready).not.toHaveBeenCalled()
    expect(fsTables.statCalls).toEqual([])
  })
})

// ---------------------------------------------------------------------------
// Initial scan
// ---------------------------------------------------------------------------

describe('initial scan of the folder', () => {
  it('reports every existing file with isInitial true, walking subfolders', async () => {
    const sub = join(ROOT, 'Season 1')
    fsTables.dirs.set(ROOT, [fileEntry('a.mkv'), dirEntry('Season 1')])
    fsTables.dirs.set(sub, [fileEntry('e01.mkv')])
    fsTables.sizes.set(join(ROOT, 'a.mkv'), 1)
    fsTables.sizes.set(join(sub, 'e01.mkv'), 2)

    await startOn()
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(ready.mock.calls.map((call) => call[0]).sort()).toEqual(
      [join(ROOT, 'a.mkv'), join(sub, 'e01.mkv')].sort(),
    )
    for (const call of ready.mock.calls) expect(call[1]).toEqual({ isInitial: true })
  })

  it('applies the same ignore rules to the scan and does not descend into dot-folders', async () => {
    fsTables.dirs.set(ROOT, [
      fileEntry('keep.mkv'), fileEntry('.hidden'), fileEntry('x.tmp'), fileEntry('y.part'),
      dirEntry('.git'),
    ])
    fsTables.dirs.set(join(ROOT, '.git'), [fileEntry('HEAD')])
    fsTables.sizes.set(join(ROOT, 'keep.mkv'), 1)

    await startOn()
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(ready.mock.calls.map((call) => call[0])).toEqual([join(ROOT, 'keep.mkv')])
  })

  it('skips entries that are neither files nor folders (links, devices)', async () => {
    fsTables.dirs.set(ROOT, [otherEntry('shortcut'), fileEntry('real.mkv')])
    fsTables.sizes.set(join(ROOT, 'real.mkv'), 1)

    await startOn()
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(ready.mock.calls.map((call) => call[0])).toEqual([join(ROOT, 'real.mkv')])
  })

  it('warns about an unreadable subfolder and carries on with the rest', async () => {
    fsTables.dirs.set(ROOT, [dirEntry('locked'), fileEntry('ok.mkv')])
    const denied = new Error('EPERM: operation not permitted')
    denied.code = 'EPERM'
    fsTables.dirs.set(join(ROOT, 'locked'), denied)
    fsTables.sizes.set(join(ROOT, 'ok.mkv'), 1)

    await startOn()
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(logged('warn', `cannot read dir ${join(ROOT, 'locked')}: EPERM`)).toBe(true)
    expect(ready.mock.calls.map((call) => call[0])).toEqual([join(ROOT, 'ok.mkv')])
  })

  it('reports a status update when the scan finishes', async () => {
    await startOn()
    expect(statusCalls.length).toBeGreaterThanOrEqual(1)
    expect(statusCalls[statusCalls.length - 1].c1).toEqual({
      watching: true, folder: ROOT, state: 'watching', file: null,
    })
  })

  it('lets a live event that lands inside the debounce of a scanned file win: reported once, isInitial false', async () => {
    fsTables.dirs.set(ROOT, [fileEntry('a.mkv')])
    const file = join(ROOT, 'a.mkv')
    fsTables.sizes.set(file, 1)

    const instance = await startOn()
    instance.emit('change', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(ready).toHaveBeenCalledTimes(1)
    expect(ready).toHaveBeenCalledWith(file, { isInitial: false })
  })

  it('stops scanning when the watcher is stopped mid-scan', async () => {
    fsTables.dirs.set(ROOT, [dirEntry('a'), dirEntry('b')])
    fsTables.dirs.set(join(ROOT, 'a'), [fileEntry('1.mkv')])
    fsTables.dirs.set(join(ROOT, 'b'), [fileEntry('2.mkv')])
    fsTables.sizes.set(join(ROOT, 'a', '1.mkv'), 1)
    fsTables.sizes.set(join(ROOT, 'b', '2.mkv'), 1)

    watcherModule.startWatcher('c1', ROOT, ready, () => {})
    watcherModule.stopWatcher('c1')
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS + 1000)

    expect(ready).not.toHaveBeenCalled()
  })

  it('logs and survives a scan that fails outright', async () => {
    fsTables.dirs.set(ROOT, new Error('EIO: i/o error'))
    await startOn()
    expect(logged('warn', `Watcher [c1] cannot read dir ${ROOT}: EIO`)).toBe(true)
    expect(watcherModule.isWatching('c1')).toBe(true)
  })
})

// ---------------------------------------------------------------------------
// Start, stop, pause, resume and status
// ---------------------------------------------------------------------------

describe('watcher states', () => {
  it('lists nothing before any watcher starts', () => {
    expect(watcherModule.listWatcherStates()).toEqual({})
    expect(watcherModule.isWatching('c1')).toBe(false)
  })

  it('lists a started watcher as watching its folder with no current file', async () => {
    await startOn()
    expect(watcherModule.listWatcherStates()).toEqual({
      c1: { watching: true, folder: ROOT, state: 'watching', file: null },
    })
    expect(watcherModule.isWatching('c1')).toBe(true)
  })

  it('shows enqueueing and the file name while a file is being checked, then watching again', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: true, folder: ROOT, state: 'enqueueing', file: 'movie.mkv',
    })

    await vi.advanceTimersByTimeAsync(4 * POLL_MS)
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: true, folder: ROOT, state: 'watching', file: null,
    })
  })

  it('pushes a status update when checking starts and when it ends', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()
    statusCalls.length = 0

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(statusCalls.map((states) => states.c1.state)).toEqual(['enqueueing', 'watching'])
  })

  it('names the most recently started file while several are checked, until all are done', async () => {
    const first = join(ROOT, 'a.mkv')
    const second = join(ROOT, 'b.mkv')
    fsTables.sizes.set(first, 1)
    fsTables.sizes.set(second, [1, 2]) // b takes one poll longer
    const instance = await startOn()

    instance.emit('add', first)
    instance.emit('add', second)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS)
    expect(watcherModule.listWatcherStates().c1.file).toBe('b.mkv')

    await vi.advanceTimersByTimeAsync(4 * POLL_MS) // a done, b still polling
    expect(ready.mock.calls.map((call) => call[0])).toEqual([first])
    expect(watcherModule.listWatcherStates().c1).toMatchObject({ state: 'enqueueing', file: 'b.mkv' })

    await vi.advanceTimersByTimeAsync(POLL_MS)
    expect(watcherModule.listWatcherStates().c1).toMatchObject({ state: 'watching', file: null })
  })

  it('keeps a paused watcher listed with watching false but state still watching', async () => {
    await startOn()
    watcherModule.pauseWatcher('c1')
    expect(watcherModule.isWatching('c1')).toBe(false)
    expect(watcherModule.listWatcherStates().c1).toEqual({
      watching: false, folder: ROOT, state: 'watching', file: null,
    })
  })

  it('ignores fs events while paused and handles them again after resume', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()

    watcherModule.pauseWatcher('c1')
    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).not.toHaveBeenCalled()

    watcherModule.resumeWatcher('c1')
    expect(watcherModule.isWatching('c1')).toBe(true)
    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    expect(ready).toHaveBeenCalledTimes(1)
  })

  it('abandons a file whose check is running when the watcher is paused', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()

    instance.emit('add', file)
    await vi.advanceTimersByTimeAsync(DEBOUNCE_MS + POLL_MS)
    watcherModule.pauseWatcher('c1')
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)
    watcherModule.resumeWatcher('c1')
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(ready).not.toHaveBeenCalled()
  })

  it('removes a stopped watcher from the list, closes chokidar and drops pending files', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    const instance = await startOn()

    instance.emit('add', file)
    watcherModule.stopWatcher('c1')
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(instance.close).toHaveBeenCalledTimes(1)
    expect(ready).not.toHaveBeenCalled()
    expect(watcherModule.listWatcherStates()).toEqual({})
    expect(logged('info', 'Watcher [c1] stopped.')).toBe(true)
  })

  it('treats stopping or pausing an unknown connection as a no-op', () => {
    expect(() => watcherModule.stopWatcher('nope')).not.toThrow()
    expect(() => watcherModule.pauseWatcher('nope')).not.toThrow()
    expect(() => watcherModule.resumeWatcher('nope')).not.toThrow()
    expect(watcherModule.listWatcherStates()).toEqual({})
  })

  it('stops every watcher at once', async () => {
    fsTables.dirs.set('/home/user/Music', [])
    const first = await startOn('c1', ROOT)
    const second = await startOn('c2', '/home/user/Music')

    watcherModule.stopAllWatchers()

    expect(first.close).toHaveBeenCalled()
    expect(second.close).toHaveBeenCalled()
    expect(watcherModule.listWatcherStates()).toEqual({})
  })

  it('restarting a connection replaces its watcher: the old one is closed and its pending files dropped', async () => {
    const file = join(ROOT, 'movie.mkv')
    fsTables.sizes.set(file, 1)
    fsTables.dirs.set('/home/user/Music', [])
    const old = await startOn('c1', ROOT)

    old.emit('add', file)
    await startOn('c1', '/home/user/Music')
    await vi.advanceTimersByTimeAsync(READY_AFTER_MS)

    expect(old.close).toHaveBeenCalledTimes(1)
    expect(ready).not.toHaveBeenCalled()
    expect(watcherModule.listWatcherStates()).toEqual({
      c1: { watching: true, folder: '/home/user/Music', state: 'watching', file: null },
    })
  })

  it('runs one independent watcher per connection', async () => {
    const music = '/home/user/Music'
    fsTables.dirs.set(music, [])
    const first = await startOn('c1', ROOT)
    await startOn('c2', music)

    watcherModule.stopWatcher('c2')

    expect(first.close).not.toHaveBeenCalled()
    expect(Object.keys(watcherModule.listWatcherStates())).toEqual(['c1'])
  })
})

describe('remote checker held during the initial scan', () => {
  it('closes the registered checker when the watcher stops', async () => {
    await startOn()
    const checker = { close: vi.fn() }
    watcherModule.setWatcherChecker('c1', checker)

    watcherModule.stopWatcher('c1')

    expect(checker.close).toHaveBeenCalledTimes(1)
  })

  it('ignores a checker whose close throws', async () => {
    await startOn()
    watcherModule.setWatcherChecker('c1', { close: () => { throw new Error('already closed') } })
    expect(() => watcherModule.stopWatcher('c1')).not.toThrow()
  })

  it('ignores a checker registered for an unknown connection', () => {
    expect(() => watcherModule.setWatcherChecker('nope', { close: vi.fn() })).not.toThrow()
    expect(watcherModule.listWatcherStates()).toEqual({})
  })
})
