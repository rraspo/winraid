import { readFileSync } from 'fs'
import { writeFile } from 'fs/promises'

// Per-connection size-scan results, persisted across restarts in one JSON file.
export function createSizeCache(file, log) {
  function readAll() {
    try { return JSON.parse(readFileSync(file, 'utf8')) } catch { return {} }
  }

  function load(connectionId) {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return null
    return readAll()[connectionId] ?? null
  }

  async function save(connectionId, data) {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return { ok: false }
    try {
      const all = readAll()
      all[connectionId] = data
      writeFile(file, JSON.stringify(all)).catch((e) => log('warn', `size cache write failed: ${e.message}`))
      return { ok: true }
    } catch (e) {
      log('warn', `size cache save failed: ${e.message}`)
      return { ok: false }
    }
  }

  return { load, save }
}
