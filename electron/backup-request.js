import { resolve, sep } from 'path'

// Checks a backup:run request from the renderer before any connection is
// opened. Returns the error to refuse with, or null when the request is fine.
// Checked in order: destination, connection id, sources.
export function checkBackupRequest(cfg, homeDir) {
  const config = cfg && typeof cfg === 'object' ? cfg : {}

  // A broad destination (e.g. C:\) would make the per-file traversal guard
  // inside the run trivially pass for any file, so it must be a subdirectory
  // of home.
  if (typeof config.localDest !== 'string' || !config.localDest.trim()) return 'invalid destination'
  const homePrefix = homeDir.endsWith(sep) ? homeDir : homeDir + sep
  const resolvedDest = resolve(config.localDest)
  if (resolvedDest === homeDir || !resolvedDest.startsWith(homePrefix)) return 'invalid destination'

  if (!config.connectionId || typeof config.connectionId !== 'string') return 'connectionId is required.'

  if (!Array.isArray(config.sources) || !config.sources.every((source) => typeof source === 'string')) {
    return 'invalid sources'
  }
  return null
}
