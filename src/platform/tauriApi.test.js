import { describe, it, expect, vi } from 'vitest'
import { readFileSync } from 'fs'
import { resolve } from 'path'
import { buildTauriApi, NOT_PORTED } from './tauriApi'
import manifest from './preloadManifest.json'
import { parsePreload, commandName } from '../../scripts/tauri-api-manifest.js'

const preloadSource = readFileSync(resolve(import.meta.dirname, '../../electron/preload.js'), 'utf8')
const expected = parsePreload(preloadSource)

function lookup(api, path) {
  return path.split('.').reduce((node, part) => node?.[part], api)
}

function makeApi(overrides = {}) {
  const invoke = vi.fn().mockResolvedValue('ok')
  const listen = vi.fn().mockResolvedValue(() => {})
  const onNotPorted = vi.fn()
  const api = buildTauriApi({ invoke, listen, onNotPorted, ...overrides })
  return { api, invoke, listen, onNotPorted }
}

describe('preload coverage', () => {
  it('keeps the generated manifest in step with electron/preload.js', () => {
    expect(manifest, 'run: npm run tauri:manifest').toEqual(expected)
  })

  it('parses a Windows checkout of preload.js (CRLF line endings) the same way', () => {
    expect(parsePreload(preloadSource.replace(/\r?\n/g, '\r\n'))).toEqual(expected)
  })

  it('exposes every preload method as a function on the shim', () => {
    const { api } = makeApi()
    const missing = expected.map((entry) => entry.path).filter((path) => typeof lookup(api, path) !== 'function')
    expect(missing).toEqual([])
  })

  it('exposes nothing the preload does not', () => {
    const { api } = makeApi()
    const paths = new Set(expected.map((entry) => entry.path))
    const extra = []
    for (const [key, value] of Object.entries(api)) {
      if (typeof value === 'function') {
        if (!paths.has(key)) extra.push(key)
      } else {
        for (const sub of Object.keys(value)) if (!paths.has(`${key}.${sub}`)) extra.push(`${key}.${sub}`)
      }
    }
    expect(extra).toEqual([])
  })

  it('maps every invoke channel to a unique command name', () => {
    const commands = expected.filter((entry) => entry.kind === 'invoke').map((entry) => entry.command)
    expect(commands).toHaveLength(102)
    expect(new Set(commands).size).toBe(commands.length)
  })
})

describe('command names', () => {
  it.each([
    ['app:version', 'app_version'],
    ['remote:trashCheck', 'remote_trash_check'],
    ['dialog:selectFolder', 'dialog_select_folder'],
    ['size:load-cache', 'size_load_cache'],
    ['window:toggle-maximize', 'window_toggle_maximize'],
  ])('%s -> %s', (channel, command) => {
    expect(commandName(channel)).toBe(command)
  })
})

describe('invoke mapping', () => {
  it('forwards positional arguments as { args }', async () => {
    const { api, invoke } = makeApi()
    await api.remote.readFile('conn-1', '/a/b.txt')
    expect(invoke).toHaveBeenCalledWith('remote_read_file', { args: ['conn-1', '/a/b.txt'] })
  })

  it('maps top-level methods', async () => {
    const { api, invoke } = makeApi()
    await api.getVersion()
    await api.selectDownloadPath('x.bin', false)
    expect(invoke).toHaveBeenNthCalledWith(1, 'app_version', { args: [] })
    expect(invoke).toHaveBeenNthCalledWith(2, 'dialog_select_download_path', { args: ['x.bin', false] })
  })

  it('resolves with the command result', async () => {
    const { api } = makeApi()
    await expect(api.window.isMaximized()).resolves.toBe('ok')
  })

  it('getPathForFile is synchronous and does not call the backend', () => {
    const { api, invoke } = makeApi()
    expect(api.getPathForFile({ name: 'a.txt' })).toBe('')
    expect(invoke).not.toHaveBeenCalled()
  })
})

describe('not-ported errors', () => {
  const notPorted = (name) => ({ code: NOT_PORTED, message: `Not available in this build yet: ${name}` })

  it('rejects with the structured error and raises the UI hook', async () => {
    const invoke = vi.fn().mockRejectedValue(notPorted('queue_pause'))
    const { api, onNotPorted } = makeApi({ invoke })
    await expect(api.queue.pause()).rejects.toMatchObject({ code: NOT_PORTED })
    expect(onNotPorted).toHaveBeenCalledWith(notPorted('queue_pause'), 'queue_pause')
  })

  it('does not raise the hook for ordinary failures', async () => {
    const invoke = vi.fn().mockRejectedValue(new Error('boom'))
    const { api, onNotPorted } = makeApi({ invoke })
    await expect(api.queue.pause()).rejects.toThrow('boom')
    expect(onNotPorted).not.toHaveBeenCalled()
  })

  it('resolves only the boot reads to empty defaults', async () => {
    const invoke = vi.fn().mockImplementation((command) => Promise.reject(notPorted(command)))
    const { api, onNotPorted } = makeApi({ invoke })
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    await expect(api.watcher.list()).resolves.toEqual({})
    await expect(api.queue.stats()).resolves.toEqual({ lifetimeCompleted: 0 })
    await expect(api.queue.list()).resolves.toEqual([])
    expect(onNotPorted).not.toHaveBeenCalled()
    await expect(api.queue.pause()).rejects.toMatchObject({ code: NOT_PORTED })
    expect(onNotPorted).toHaveBeenCalledTimes(1)
  })

  it('no longer defaults the reads the backend now serves', async () => {
    const invoke = vi.fn().mockImplementation((command) => Promise.reject(notPorted(command)))
    const { api, onNotPorted } = makeApi({ invoke })
    await expect(api.clipboard.get()).rejects.toMatchObject({ code: NOT_PORTED })
    await expect(api.downloads.list()).rejects.toMatchObject({ code: NOT_PORTED })
    expect(onNotPorted).toHaveBeenCalledTimes(2)
  })
})

describe('event subscriptions', () => {
  it('listens on the preload channel and unwraps the payload', async () => {
    const listen = vi.fn().mockResolvedValue(() => {})
    const { api } = makeApi({ listen })
    const callback = vi.fn()
    api.queue.onUpdated(callback)
    expect(listen).toHaveBeenCalledWith('queue:updated', expect.any(Function))
    listen.mock.calls[0][1]({ payload: { type: 'added' } })
    expect(callback).toHaveBeenCalledWith({ type: 'added' })
  })

  it('returns a synchronous unsubscribe that stops the listener', async () => {
    const stop = vi.fn()
    const listen = vi.fn().mockResolvedValue(stop)
    const { api } = makeApi({ listen })
    const unsubscribe = api.watcher.onStatus(() => {})
    await Promise.resolve()
    unsubscribe()
    expect(stop).toHaveBeenCalledTimes(1)
  })

  it('stops the listener even when unsubscribed before listen() resolves', async () => {
    const stop = vi.fn()
    let resolveListen
    const listen = vi.fn().mockReturnValue(new Promise((resolve) => { resolveListen = resolve }))
    const { api } = makeApi({ listen })
    const unsubscribe = api.window.onMaximizedChanged(() => {})
    unsubscribe()
    resolveListen(stop)
    await Promise.resolve()
    expect(stop).toHaveBeenCalledTimes(1)
  })
})
