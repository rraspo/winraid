import { describe, it, expect } from 'vitest'
import { readFileSync } from 'fs'
import { resolve } from 'path'
import manifest from './preloadManifest.json'
import { parsePreload } from '../../scripts/tauri-api-manifest.js'

// Channels the media port adds on top of the ones the Electron build already
// had. The renderer asks which codecs a file holds before it shows a black
// player, cancels a running trim/rotate/crop, and listens for its progress.

const preload = parsePreload(readFileSync(resolve(import.meta.dirname, '../../electron/preload.js'), 'utf8'))

const NEW_CHANNELS = [
  { path: 'remote.mediaPlayability', kind: 'invoke', channel: 'remote:media-playability', command: 'remote_media_playability' },
  { path: 'remote.cancelEdit', kind: 'invoke', channel: 'remote:edit-cancel', command: 'remote_edit_cancel' },
  { path: 'remote.onEditProgress', kind: 'on', channel: 'edit:progress' },
]

describe('media channels', () => {
  it.each(NEW_CHANNELS)('preload.js exposes $path on $channel', (expected) => {
    expect(preload).toContainEqual(expected)
  })

  it.each(NEW_CHANNELS)('the generated manifest carries $path', (expected) => {
    expect(manifest, 'run: npm run tauri:manifest').toContainEqual(expected)
  })
})
