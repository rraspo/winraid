import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { buildTauriApi, NOT_PORTED } from './tauriApi'
import manifest from './preloadManifest.json'

/** 'remote:trashCheck' -> 'remote_trash_check', 'size:load-cache' -> 'size_load_cache'. */
function commandName(channel) {
  return channel
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/[:\-]/g, '_')
    .toLowerCase()
}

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

describe('manifest coverage', () => {
  it('exposes every manifest entry as a function on the shim', () => {
    const { api } = makeApi()
    const missing = manifest.map((entry) => entry.path).filter((path) => typeof lookup(api, path) !== 'function')
    expect(missing).toEqual([])
  })

  it('exposes nothing the manifest does not list', () => {
    const { api } = makeApi()
    const paths = new Set(manifest.map((entry) => entry.path))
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

  it('lists every path once', () => {
    const paths = manifest.map((entry) => entry.path)
    expect(new Set(paths).size).toBe(paths.length)
  })

  it('names every invoke command after its channel, once each', () => {
    const invokes = manifest.filter((entry) => entry.kind === 'invoke')
    for (const entry of invokes) expect(entry.command, entry.channel).toBe(commandName(entry.channel))
    const commands = invokes.map((entry) => entry.command)
    expect(commands).toHaveLength(106)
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
})

describe('getPathsForFiles', () => {
  const files = [{ name: 'a.txt' }]
  let post

  function replyFor(listen) {
    return listen.mock.calls.find(([channel]) => channel === 'file-paths')[1]
  }

  beforeEach(() => {
    post = vi.fn()
    window.chrome = { webview: { postMessageWithAdditionalObjects: post } }
  })
  afterEach(() => {
    delete window.chrome
    vi.useRealTimers()
  })

  it('resolves [] without calling the backend when WebView2 cannot post objects', async () => {
    delete window.chrome
    const { api, invoke } = makeApi()
    await expect(api.getPathsForFiles(files)).resolves.toEqual([])
    expect(invoke).not.toHaveBeenCalled()
  })

  it('posts the files with a request id and resolves the paths from the matching reply', async () => {
    const { api, listen } = makeApi()
    const pending = api.getPathsForFiles(files)
    await Promise.resolve()
    const [message, sent] = post.mock.calls[0]
    const { kind, id } = JSON.parse(message)
    expect(kind).toBe('winraid-file-paths')
    expect(sent).toBe(files)
    const handler = replyFor(listen)
    handler({ payload: { id: 'someone-else', paths: ['X:\\no'] } })
    handler({ payload: { id, paths: ['C:\\drop\\a.txt'] } })
    await expect(pending).resolves.toEqual(['C:\\drop\\a.txt'])
  })

  it('stops listening once answered', async () => {
    const unlisten = vi.fn()
    const listen = vi.fn().mockResolvedValue(unlisten)
    const { api } = makeApi({ listen })
    const pending = api.getPathsForFiles(files)
    await Promise.resolve()
    const { id } = JSON.parse(post.mock.calls[0][0])
    replyFor(listen)({ payload: { id, paths: [] } })
    await pending
    expect(unlisten).toHaveBeenCalled()
  })

  it('resolves [] after the timeout when no reply arrives', async () => {
    vi.useFakeTimers()
    const { api } = makeApi()
    const pending = api.getPathsForFiles(files)
    await vi.advanceTimersByTimeAsync(5100)
    await expect(pending).resolves.toEqual([])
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

  it('never resolves a not-ported read to an empty default', async () => {
    const invoke = vi.fn().mockImplementation((command) => Promise.reject(notPorted(command)))
    const { api, onNotPorted } = makeApi({ invoke })
    await expect(api.clipboard.get()).rejects.toMatchObject({ code: NOT_PORTED })
    await expect(api.downloads.list()).rejects.toMatchObject({ code: NOT_PORTED })
    await expect(api.queue.list()).rejects.toMatchObject({ code: NOT_PORTED })
    await expect(api.queue.stats()).rejects.toMatchObject({ code: NOT_PORTED })
    expect(onNotPorted).toHaveBeenCalledTimes(4)
  })
})

describe('event subscriptions', () => {
  it('listens on the manifest channel and unwraps the payload', async () => {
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
