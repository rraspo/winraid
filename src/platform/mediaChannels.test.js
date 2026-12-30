import { describe, it, expect } from 'vitest'
import manifest from './preloadManifest.json'

// Channels the renderer uses to ask which codecs a file holds before it shows
// a black player, to cancel a running trim/rotate/crop, and to follow its
// progress.

const MEDIA_CHANNELS = [
  { path: 'remote.mediaPlayability', kind: 'invoke', channel: 'remote:media-playability', command: 'remote_media_playability' },
  { path: 'remote.cancelEdit', kind: 'invoke', channel: 'remote:edit-cancel', command: 'remote_edit_cancel' },
  { path: 'remote.onEditProgress', kind: 'on', channel: 'edit:progress' },
]

describe('media channels', () => {
  it.each(MEDIA_CHANNELS)('the manifest carries $path', (expected) => {
    expect(manifest).toContainEqual(expected)
  })
})
