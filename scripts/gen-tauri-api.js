// Regenerates src/platform/preloadManifest.json from electron/preload.js.
// Run after any preload change: npm run tauri:manifest
import { readFileSync, writeFileSync } from 'fs'
import { dirname, resolve } from 'path'
import { fileURLToPath } from 'url'
import { parsePreload } from './tauri-api-manifest.js'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const entries = parsePreload(readFileSync(resolve(root, 'electron/preload.js'), 'utf8'))
writeFileSync(resolve(root, 'src/platform/preloadManifest.json'), `${JSON.stringify(entries, null, 2)}\n`)
console.log(`preloadManifest.json: ${entries.length} entries`)
