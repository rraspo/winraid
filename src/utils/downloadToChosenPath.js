// Append a filename to a local-OS directory path, picking the separator
// from whatever the base already uses (Windows folder dialogs return
// backslash paths; if a forward-slash base ever sneaks in we accept it).
export function joinLocalPath(base, name) {
  const trimmed = base.replace(/[/\\]+$/, '')
  const sep = trimmed.includes('\\') ? '\\' : '/'
  return `${trimmed}${sep}${name}`
}

// Asks where to save, then starts the background download job. A folder lands
// under the chosen folder, by its own name. Resolves to null when the dialog
// was cancelled or the job started, otherwise to the failure message.
export async function downloadToChosenPath(connectionId, remotePath, entryName, isDir) {
  const localPath = await window.winraid?.selectDownloadPath(entryName, isDir)
  if (!localPath) return null
  const destination = isDir ? joinLocalPath(localPath, entryName) : localPath
  const res = await window.winraid?.downloads.start(connectionId, [{ remotePath, localPath, isDir }], destination)
  return res?.ok ? null : `Download failed: ${res?.error ?? 'could not start'}`
}
