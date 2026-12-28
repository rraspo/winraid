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
// with no media error (the picture plays, the sound does not). `message` is
// English, names the codec (uppercase) when one is known, and never contains
// the text "undefined" or "null".
export function describePlaybackIssue() {
  throw new Error('not implemented')
}
