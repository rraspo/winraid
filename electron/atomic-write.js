// Puts a freshly written temp file at `path`, keeping whatever was there until
// the new file is in place. Some servers reject a rename onto an existing
// file; the fallback parks the original beside it first, so a failure at any
// step leaves the user's file recoverable instead of deleted.
//
// Resolves { ok: true } or { ok: false, error }; the caller owns removing the
// temp file on failure.
function sftpRename(sftp, from, to) {
  return new Promise((resolve) => sftp.rename(from, to, (err) => resolve(err ? { error: err.message } : {})))
}

export async function moveIntoPlace(sftp, temp, path, aside) {
  if (!(await sftpRename(sftp, temp, path)).error) return { ok: true }

  const parked = await sftpRename(sftp, path, aside)
  if (parked.error) return { ok: false, error: parked.error }

  const placed = await sftpRename(sftp, temp, path)
  if (placed.error) {
    const restored = await sftpRename(sftp, aside, path)
    if (restored.error) {
      return {
        ok: false,
        error: `${placed.error}. The previous version could not be put back (${restored.error}) and is kept as ${aside}`,
      }
    }
    return { ok: false, error: placed.error }
  }

  // A leftover aside copy is harmless: the save itself succeeded.
  await new Promise((resolve) => sftp.unlink(aside, () => resolve()))
  return { ok: true }
}
