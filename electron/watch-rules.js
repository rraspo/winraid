import { extname } from 'path'

// Which local files the watcher and the file-detected callback leave alone.
// Kept dependency-free so the rules can be unit tested without chokidar or
// Electron, and mirrored one for one by the Rust watcher.

/**
 * Names the watcher never reports, judged on the base name alone: dotfiles
 * and dot-folders (a dot-folder hides its whole subtree), and the `.tmp` /
 * `.part` suffixes downloaders and editors write while a file is incomplete.
 * The suffix match is case-sensitive.
 * @param {string} name base name of a file or folder
 * @returns {boolean}
 */
export function isIgnoredName(name) {
  return name.startsWith('.') || name.endsWith('.tmp') || name.endsWith('.part')
}

/**
 * Whether a connection's extension filters keep a detected file from being
 * queued. The file's extension is lower-cased; the lists are compared as
 * stored. A non-empty `extensions` list is an allow list; `ignoredExtensions`
 * is applied after it and blocks even an allowed extension.
 * @param {string} filePath
 * @param {{ extensions?: string[], ignoredExtensions?: string[] }} conn
 * @returns {boolean}
 */
export function isExtensionBlocked(filePath, conn) {
  const ext = extname(filePath).toLowerCase()
  if (conn.extensions?.length > 0 && !conn.extensions.includes(ext)) return true
  if (conn.ignoredExtensions?.length > 0 && conn.ignoredExtensions.includes(ext)) return true
  return false
}
