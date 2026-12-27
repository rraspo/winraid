// window.winraid for the Tauri shell. Same method names and call shapes as
// electron/preload.js, generated from it (see preloadManifest.json): every
// invoke-style call becomes invoke('<domain>_<name>', { args: [...] }) and
// every on* subscription becomes a Tauri listen() that hands back a
// synchronous unsubscribe, exactly like the preload helper.
//
// A command the Rust side has not ported yet rejects with
// { code: 'NOT_PORTED', message }. The shim shows that message as a toast
// (once per command per session) and still rejects, so callers keep their
// own error handling.
import manifest from './preloadManifest.json'

export const NOT_PORTED = 'NOT_PORTED'

// Pure reads of empty state the UI needs in order to draw its first frame.
// Everything else that is not ported fails loudly.
const BOOT_DEFAULTS = {
  config_get: (args) => (args[0] == null ? {} : null),
  watcher_list: () => ({}),
  queue_list: () => [],
  queue_stats: () => ({ lifetimeCompleted: 0 }),
  activity_tail: () => [],
  downloads_list: () => [],
  clipboard_get: () => null,
  system_accent_color: () => null,
}

function isNotPorted(error) {
  return error != null && typeof error === 'object' && error.code === NOT_PORTED
}

function setPath(target, path, value) {
  const parts = path.split('.')
  let node = target
  for (const part of parts.slice(0, -1)) node = node[part] ??= {}
  node[parts.at(-1)] = value
}

/**
 * Builds the API object. `invoke` and `listen` are injected so the mapping is
 * testable without a Tauri runtime; `onNotPorted(error, command)` is the UI hook.
 */
export function buildTauriApi({ invoke, listen, onNotPorted = () => {} }) {
  const api = {}

  const call = async (command, args) => {
    try {
      return await invoke(command, { args })
    } catch (error) {
      if (isNotPorted(error)) {
        const fallback = BOOT_DEFAULTS[command]
        if (fallback) {
          console.warn(`[tauri] ${command} is not ported; resolving the empty default`)
          return fallback(args)
        }
        onNotPorted(error, command)
      }
      throw error
    }
  }

  for (const entry of manifest) {
    if (entry.kind === 'invoke') {
      setPath(api, entry.path, (...args) => call(entry.command, args))
    } else if (entry.kind === 'on') {
      setPath(api, entry.path, (callback) => {
        let unlisten = null
        let disposed = false
        listen(entry.channel, (event) => callback(event.payload)).then((stop) => {
          if (disposed) stop()
          else unlisten = stop
        })
        return () => {
          disposed = true
          if (unlisten) unlisten()
        }
      })
    } else {
      // getPathForFile is synchronous and Tauri hands drop paths to the webview
      // through its own drag-drop event, not through File objects.
      setPath(api, entry.path, () => '')
    }
  }
  return api
}

/** Installs window.winraid when running inside Tauri; a no-op anywhere else. */
export async function installTauriApi() {
  if (!window.__TAURI_INTERNALS__) return false
  const [{ invoke }, { listen }, toast] = await Promise.all([
    import('@tauri-apps/api/core'),
    import('@tauri-apps/api/event'),
    import('../services/toast'),
  ])
  window.winraid = buildTauriApi({
    invoke,
    listen,
    onNotPorted: (error, command) => toast.show({ id: `not-ported:${command}`, type: 'error', msg: error.message }),
  })
  return true
}
