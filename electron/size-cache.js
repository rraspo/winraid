import { readFile, writeFile, rename, rm } from 'fs/promises'
import { basename, dirname, extname, join } from 'path'

// Per-connection size-scan results, persisted across restarts in one JSON file.
//
// Saves are read-modify-write on the whole file, so they run one at a time;
// two overlapping saves would otherwise each start from the same snapshot and
// the later write would drop the earlier entry. Each write goes to a temp file
// and is renamed into place, so a crash leaves the old file or the new one.
// A file that cannot be parsed is moved aside, never written over: it may still
// hold other connections' results worth recovering.
export function createSizeCache(file, log) {
  let queue = Promise.resolve()

  // Resolves the parsed cache, `{}` when there is none yet, or throws when the
  // file exists but is not a JSON object (error.corrupt) or cannot be read.
  async function readAll() {
    let text
    try {
      text = await readFile(file, 'utf8')
    } catch (error) {
      if (error.code === 'ENOENT') return {}
      throw error
    }
    let parsed
    try {
      parsed = JSON.parse(text)
    } catch {
      parsed = null
    }
    if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
      const error = new Error('size cache is not a JSON object')
      error.corrupt = true
      throw error
    }
    return parsed
  }

  async function setCorruptFileAside() {
    const extension = extname(file)
    const stamp = new Date().toISOString().replace(/[:.]/g, '-')
    const aside = join(dirname(file), `${basename(file, extension)}.corrupt-${stamp}${extension}`)
    await rename(file, aside)
    log('warn', `size cache was unreadable; kept as ${aside}`)
  }

  async function load(connectionId) {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return null
    try {
      return (await readAll())[connectionId] ?? null
    } catch {
      return null
    }
  }

  async function saveNow(connectionId, data) {
    let all
    try {
      all = await readAll()
    } catch (error) {
      if (!error.corrupt) throw error
      await setCorruptFileAside()
      all = {}
    }
    all[connectionId] = data
    const temp = `${file}.tmp`
    try {
      await writeFile(temp, JSON.stringify(all))
      await rename(temp, file)
    } catch (error) {
      await rm(temp, { force: true })
      throw error
    }
  }

  function save(connectionId, data) {
    if (typeof connectionId !== 'string' || !connectionId.trim()) return Promise.resolve({ ok: false })
    const result = queue.then(() => saveNow(connectionId, data)).then(
      () => ({ ok: true }),
      (error) => {
        log('warn', `size cache save failed: ${error.message}`)
        return { ok: false }
      },
    )
    queue = result
    return result
  }

  return { load, save }
}
