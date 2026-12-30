// Keeps the Tauri shell's version in step with package.json at release time.
// The installer, the updater feed and the running app all read the version from
// src-tauri, so a release that bumped only package.json would ship a 4.0.0 tag
// whose installer still says 3.2.0.

const fs = require('fs')
const path = require('path')

function replaceOnce(text, pattern, replacement, label) {
  if (!pattern.test(text)) throw new Error(`${label}: no version line found to update`)
  return text.replace(pattern, replacement)
}

// Returns the files whose content changed.
function stampTauriVersion(root, version) {
  const dir = path.join(root, 'src-tauri')
  const edits = [
    ['tauri.conf.json', (text) => replaceOnce(text, /("version"\s*:\s*")[^"]+(")/, `$1${version}$2`, 'tauri.conf.json')],
    ['Cargo.toml', (text) => replaceOnce(text, /(\[package\]\nname = "winraid"\nversion = ")[^"]+(")/, `$1${version}$2`, 'Cargo.toml')],
    ['Cargo.lock', (text) => replaceOnce(text, /(name = "winraid"\nversion = ")[^"]+(")/, `$1${version}$2`, 'Cargo.lock')],
  ]
  const changed = []
  for (const [file, edit] of edits) {
    const target = path.join(dir, file)
    const before = fs.readFileSync(target, 'utf8')
    const after = edit(before)
    if (after !== before) {
      fs.writeFileSync(target, after)
      changed.push(path.join('src-tauri', file))
    }
  }
  return changed
}

module.exports = { stampTauriVersion }
