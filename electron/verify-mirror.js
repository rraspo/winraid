import { join, relative, resolve } from 'path'
import { isWithinBase } from './path-guard.js'

// Mirror verification: which local files are safely on the NAS, and removing
// the local copies the user confirmed afterwards. The result decides whether a
// local file may be deleted, so it answers "is it there and complete" and
// never guesses: a file counts as confirmed only when the remote size equals
// the local size, and a failure that is not "no such file" is reported as
// unverified instead of being read as missing or as present.

const NO_SUCH_FILE = 2

function remotePathFor(remoteBase, rel) {
  return remoteBase ? `${remoteBase}/${rel}` : `/${rel}`
}

// Resolves to { size } of the remote file, or throws the stat error.
async function remoteSize(statRemote, remotePath) {
  const attrs = await statRemote(remotePath)
  if (typeof attrs?.isDirectory === 'function' && attrs.isDirectory()) return { size: null, isDirectory: true }
  return { size: Number.isFinite(attrs?.size) ? attrs.size : null }
}

export async function verifyClean({ localFolder, localFiles, remoteBase, statRemote, localSize }) {
  const confirmed = []
  const notFound = []
  const mismatched = []
  const unverified = []

  for (const localFile of localFiles) {
    const rel = relative(localFolder, localFile).replace(/\\/g, '/')
    let expected
    try {
      expected = await localSize(localFile)
    } catch (err) {
      unverified.push({ file: rel, error: `Cannot read local file: ${err.message}` })
      continue
    }

    let remote
    try {
      remote = await remoteSize(statRemote, remotePathFor(remoteBase, rel))
    } catch (err) {
      if (err?.code === NO_SUCH_FILE) notFound.push(rel)
      else unverified.push({ file: rel, error: err?.message || 'Could not check the remote file' })
      continue
    }

    if (remote.isDirectory) mismatched.push(rel)
    else if (remote.size === null) unverified.push({ file: rel, error: 'The server did not report a size' })
    else if (remote.size === expected) confirmed.push(rel)
    else mismatched.push(rel)
  }

  return { total: localFiles.length, confirmed, notFound, mismatched, unverified }
}

// Sends the listed files to the Recycle Bin. A bin that refuses a file leaves
// it where it is and reports why: this runs after the user confirmed a verify
// result, so an outright delete as a fallback would turn a refused bin into
// permanent loss.
export async function verifyDelete({ localFolder, relPaths }, { trashItem, statLocal, log = () => {} }) {
  if (!localFolder) return { ok: false, error: 'No local folder specified.' }
  const resolvedFolder = resolve(localFolder)
  // Block drive roots (e.g. C:\, D:\, /)
  if (/^[A-Za-z]:\\?$/.test(localFolder) || /^[A-Za-z]:\\?$/.test(resolvedFolder) || resolvedFolder === '/') {
    return { ok: false, error: 'Refusing to delete from a drive root.' }
  }

  let deleted = 0
  const errors = []
  for (const rel of relPaths) {
    const abs = join(resolvedFolder, rel)
    // Path traversal guard
    if (!isWithinBase(resolvedFolder, abs)) {
      errors.push({ file: rel, error: 'Path traversal blocked.' })
      continue
    }
    try {
      if (!(await statLocal(abs)).isFile()) throw new Error('Not a file')
      await trashItem(abs)
      deleted++
      log('info', `Local file moved to the Recycle Bin: ${abs}`)
    } catch (err) {
      log('error', `Local delete failed: ${abs} — ${err.message}`)
      errors.push({ file: rel, error: err.message })
    }
  }
  return { ok: true, deleted, errors }
}
