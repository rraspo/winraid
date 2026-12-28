// Turns what the backend's stream-table verdict (remote:media-playability) and
// the player's own failure say into the one message the preview shows instead
// of a black player. The webview cannot decode some codecs Electron's Chromium
// could (HEVC without the Windows extension, ProRes, AC-3 audio...).
//
// describePlaybackIssue({ status, codec, mediaErrorCode }) returns null when
// there is nothing to tell the user, else { kind, severity, message }:
//
//   status 'unplayable'                    -> kind 'unsupported-video'  error
//   status 'risky' and mediaErrorCode 4    -> kind 'hevc-extension'     error
//   status 'silent'                        -> kind 'unsupported-audio'  warning
//   mediaErrorCode 4, any other status     -> kind 'unsupported'        error
//   mediaErrorCode 3                       -> kind 'decode'             error
//   mediaErrorCode 2                       -> kind 'network'            error
//   mediaErrorCode 1 (aborted), nothing    -> null
//
// An 'unplayable' verdict wins over any media error code; 'silent' shows even
// with no media error (the picture plays, the sound does not).
const MEDIA_ERR_NETWORK = 2
const MEDIA_ERR_DECODE = 3
const MEDIA_ERR_NOT_SUPPORTED = 4

function codecLabel(codec) {
  return typeof codec === 'string' && codec.trim() ? codec.trim().toUpperCase() : null
}

export function describePlaybackIssue({ status, codec, mediaErrorCode } = {}) {
  const label = codecLabel(codec)

  if (status === 'unplayable') {
    return {
      kind: 'unsupported-video',
      severity: 'error',
      message: label
        ? `This video uses the ${label} format, which cannot be played here.`
        : 'This video uses a format that cannot be played here.',
    }
  }
  if (status === 'risky' && mediaErrorCode === MEDIA_ERR_NOT_SUPPORTED) {
    return {
      kind: 'hevc-extension',
      severity: 'error',
      message: `This video uses ${label ?? 'HEVC'} (H.265). Install the HEVC Video Extensions from the Microsoft Store to play it.`,
    }
  }
  if (status === 'silent') {
    return {
      kind: 'unsupported-audio',
      severity: 'warning',
      message: label
        ? `The ${label} audio in this video cannot be played here, so it will play without sound.`
        : 'The audio in this video cannot be played here, so it will play without sound.',
    }
  }
  if (mediaErrorCode === MEDIA_ERR_NOT_SUPPORTED) {
    return { kind: 'unsupported', severity: 'error', message: 'This file cannot be played here: its format is not supported.' }
  }
  if (mediaErrorCode === MEDIA_ERR_DECODE) {
    return { kind: 'decode', severity: 'error', message: 'This file could not be decoded, it may be damaged or use an unsupported feature.' }
  }
  if (mediaErrorCode === MEDIA_ERR_NETWORK) {
    return { kind: 'network', severity: 'error', message: 'The video could not be loaded from the NAS. Check the connection and try again.' }
  }
  return null
}
