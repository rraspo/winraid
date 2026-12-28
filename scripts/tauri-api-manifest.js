// Reads electron/preload.js as text and derives the list of window.winraid
// methods the Tauri shim has to provide. The preload file stays the single
// source of truth: src/platform/preloadManifest.json is generated from it
// (npm run tauri:manifest) and a test fails when the two drift apart.

const GROUP_START = /^ {2}(\w+): \{\s*$/
const METHOD = /^( {2}| {4})(\w+):\s*\([^)]*\)\s*=>\s*(.*)$/

// ipcRenderer.invoke('a:b', ...) / on('a:b', cb) / webUtils.getPathForFile(file)
const INVOKE_CALL = /^ipcRenderer\.invoke\(\s*'([^']+)'/
const ON_CALL = /^on\(\s*'([^']+)'/
const SYNC_CALL = /^webUtils\.getPathForFile\(/

/** 'remote:trashCheck' -> 'remote_trash_check', 'size:load-cache' -> 'size_load_cache'. */
export function commandName(channel) {
  return channel
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/[:\-]/g, '_')
    .toLowerCase()
}

export function parsePreload(source) {
  // A Windows checkout has CRLF line endings; the patterns below are line-anchored.
  const lines = source.split(/\r?\n/)
  const entries = []
  let group = null

  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index]
    const groupMatch = GROUP_START.exec(line)
    if (groupMatch) {
      group = groupMatch[1]
      continue
    }
    if (/^ {2}\},?\s*$/.test(line)) {
      group = null
      continue
    }

    const methodMatch = METHOD.exec(line)
    if (!methodMatch) continue
    const [, indent, name, rest] = methodMatch
    const topLevel = indent.length === 2
    if (topLevel && group) continue
    if (!topLevel && !group) continue

    // The call may sit on the next line (long signatures wrap after the arrow).
    let body = rest.trim()
    if (body === '') body = lines[index + 1].trim()

    const path = topLevel ? name : `${group}.${name}`
    const invokeMatch = INVOKE_CALL.exec(body)
    const onMatch = ON_CALL.exec(body)
    if (invokeMatch) {
      entries.push({ path, kind: 'invoke', channel: invokeMatch[1], command: commandName(invokeMatch[1]) })
    } else if (onMatch) {
      entries.push({ path, kind: 'on', channel: onMatch[1] })
    } else if (SYNC_CALL.test(body)) {
      entries.push({ path, kind: 'sync' })
    } else {
      throw new Error(`preload.js: cannot classify ${path}: ${body}`)
    }
  }
  return entries
}
