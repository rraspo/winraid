import { describe, it, expect } from 'vitest'
import { describePlaybackIssue } from './playbackIssue'

const MEDIA_ERR = { aborted: 1, network: 2, decode: 3, notSupported: 4 }

function issue(args) {
  return describePlaybackIssue(args)
}

describe('describePlaybackIssue', () => {
  it('says nothing when the file is playable and the player is happy', () => {
    expect(issue({ status: 'playable', codec: null, mediaErrorCode: null })).toBeNull()
    expect(issue({ status: 'unknown', codec: null })).toBeNull()
    expect(issue({})).toBeNull()
    expect(issue()).toBeNull()
  })

  it('condemns a codec the webview never plays, whatever the player said', () => {
    for (const mediaErrorCode of [null, undefined, MEDIA_ERR.notSupported, MEDIA_ERR.decode]) {
      const result = issue({ status: 'unplayable', codec: 'prores', mediaErrorCode })
      expect(result).toMatchObject({ kind: 'unsupported-video', severity: 'error' })
      expect(result.message).toContain('PRORES')
    }
  })

  it('lets an HEVC file play until the player refuses it, then points at the Windows extension', () => {
    expect(issue({ status: 'risky', codec: 'hevc', mediaErrorCode: null })).toBeNull()
    const refused = issue({ status: 'risky', codec: 'hevc', mediaErrorCode: MEDIA_ERR.notSupported })
    expect(refused).toMatchObject({ kind: 'hevc-extension', severity: 'error' })
    expect(refused.message).toContain('HEVC')
  })

  it('warns about missing sound even though the picture plays', () => {
    const result = issue({ status: 'silent', codec: 'ac3', mediaErrorCode: null })
    expect(result).toMatchObject({ kind: 'unsupported-audio', severity: 'warning' })
    expect(result.message).toContain('AC3')
  })

  it('reports a file the table did not condemn but the player refused', () => {
    for (const status of ['playable', 'unknown', undefined]) {
      expect(issue({ status, mediaErrorCode: MEDIA_ERR.notSupported })).toMatchObject({ kind: 'unsupported', severity: 'error' })
    }
  })

  it('tells a decode failure from a network failure', () => {
    expect(issue({ status: 'playable', mediaErrorCode: MEDIA_ERR.decode })).toMatchObject({ kind: 'decode', severity: 'error' })
    expect(issue({ status: 'playable', mediaErrorCode: MEDIA_ERR.network })).toMatchObject({ kind: 'network', severity: 'error' })
  })

  it('treats a load the user aborted as nothing to report', () => {
    expect(issue({ status: 'playable', mediaErrorCode: MEDIA_ERR.aborted })).toBeNull()
  })

  it('never prints a missing codec as undefined or null', () => {
    const results = [
      issue({ status: 'unplayable' }),
      issue({ status: 'unplayable', codec: null }),
      issue({ status: 'risky', mediaErrorCode: MEDIA_ERR.notSupported }),
      issue({ status: 'silent' }),
      issue({ mediaErrorCode: MEDIA_ERR.notSupported }),
    ]
    for (const result of results) {
      expect(result).not.toBeNull()
      expect(result.message).not.toMatch(/undefined|null/)
      expect(result.message.length).toBeGreaterThan(10)
    }
  })
})
