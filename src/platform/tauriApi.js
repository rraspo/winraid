// window.winraid for the Tauri shell. preloadManifest.json is the contract
// between the renderer and the Rust commands: one entry per method, naming its
// path on window.winraid, its kind and its channel. Adding a method means
// adding an entry there, a Rust command of the same name, and the command to
// PORTED in src-tauri/src/commands.rs. Every invoke-style call becomes
// invoke('<domain>_<name>', { args: [...] }) and every on* subscription becomes
// a Tauri listen() that hands back a synchronous unsubscribe.
//
// A command the Rust side does not answer rejects with
// { code: 'NOT_PORTED', message }. The shim shows that message as a toast
// (once per command per session) and still rejects, so callers keep their
// own error handling.
import manifest from './preloadManifest.json'

export const NOT_PORTED = 'NOT_PORTED'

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
      // JSON.stringify drops an ArrayBuffer's bytes ({}); a typed array keeps them.
      return await invoke(command, { args: args.map((arg) => (arg instanceof ArrayBuffer ? new Uint8Array(arg) : arg)) })
    } catch (error) {
      if (isNotPorted(error)) onNotPorted(error, command)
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
