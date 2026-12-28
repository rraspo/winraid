import { shQuote } from './shell-quote.js'
import { isAudioFile } from '../src/utils/fileTypes.js'
import { parseRotation, supportsDisplayRotation, rotationInputArgs, rotationOutputArgs } from './video-rotate.js'

// Seconds formatted for ffmpeg's -ss/-t (plain seconds, millisecond precision),
// rounded down: a cut point sits on a frame's own timestamp, and rounding it
// up past that timestamp would drop the frame. The micro-offset absorbs float
// noise (2.0999999999999996 is 2.100, not 2.099).
const fmtSecs = (n) => (Math.floor(Number(n) * 1000 + 1e-6) / 1000).toFixed(3)

// How far either side of a cut point to read frame timestamps.
const FRAME_PROBE_MARGIN = 0.5

// A stream copy's input seek lands on the keyframe at or before -ss, so a
// copy that starts on a keyframe seeks just past it, never to the one before.
const KEYFRAME_SEEK_NUDGE = 0.001

// The re-encoded head ends this far before the keyframe the copied tail
// starts on: ffmpeg keeps a frame that starts exactly on -to, which would put
// that keyframe in both segments. 2 ms is under half a frame up to 240 fps.
const HEAD_SEAM_MARGIN = 0.002

// How far a cut point may sit from a keyframe and still count as landing on it.
// 10 ms is under half a frame at 60 fps, so a cut the user placed on a keyframe
// is never re-encoded over float drift.
export const KEYFRAME_TOLERANCE = 0.01

// How far past the cut point to look for the next keyframe. Everything up to
// that keyframe gets re-encoded, so this also caps the re-encoded head; a GOP
// longer than this is pathological and falls back to re-encoding the selection.
export const KEYFRAME_WINDOW = 30

// Tokens that are safe to pass through to a shell unquoted. Anything else --
// paths above all -- goes through shQuote, which also rejects control chars.
const BARE_TOKEN = /^[A-Za-z0-9_.,:+=/@-]+$/

// Rotation is only ever restored here, never cleared: an unrotated source
// needs no flags at all.
const rotationIn  = (rotation) => (rotation.degrees ? rotationInputArgs(rotation) : [])
const rotationOut = (rotation) => (rotation.degrees ? rotationOutputArgs(rotation) : [])

// An ffmpeg argv rendered as one SSH exec command line.
export function shellFromArgs(args) {
  return ['ffmpeg', ...args.map((arg) => (BARE_TOKEN.test(arg) ? arg : shQuote(arg)))].join(' ')
}

// Every frame's timestamp within FRAME_PROBE_MARGIN of a cut point. Decoding
// (not just demuxing, unlike the keyframe probe) is what yields every frame;
// -copyts keeps the timestamps on the source timeline.
export function ffmpegFrameProbeArgs({ input, at }) {
  return [
    '-nostdin', '-hide_banner',
    '-ss', fmtSecs(Math.max(0, at - FRAME_PROBE_MARGIN)), '-i', input,
    '-copyts', '-to', fmtSecs(at + FRAME_PROBE_MARGIN),
    '-an', '-sn', '-vf', 'showinfo', '-f', 'null', '-',
  ]
}

// The preview shows, at time t, the frame whose timestamp is the last one at
// or before t. The cut starts on the frame shown at `start` and keeps the
// frame shown at `end` as its last. ffmpeg also keeps a frame that starts
// exactly on the end time, so the end sits halfway between the Out frame and
// the next one. A time no probed frame brackets is kept as it is.
export function snapCutToFrames({ start, end, startFrames, endFrames }) {
  const shownAtStart = startFrames.filter((time) => time <= start).at(-1)
  const shownAtEnd = endFrames.filter((time) => time <= end).at(-1)
  const afterEnd = endFrames.find((time) => time > end)
  const snappedEnd = shownAtEnd !== undefined && afterEnd !== undefined ? (shownAtEnd + afterEnd) / 2 : end
  return { start: shownAtStart ?? start, end: snappedEnd }
}

async function snapToShownFrames({ input, start, end, exec, log }) {
  try {
    const startProbe = await exec(ffmpegFrameProbeArgs({ input, at: start }))
    const endProbe = await exec(ffmpegFrameProbeArgs({ input, at: end }))
    return snapCutToFrames({
      start, end,
      startFrames: parseFrameTimes(startProbe.stderr),
      endFrames: parseFrameTimes(endProbe.stderr),
    })
  } catch (err) {
    log('warn', `Frame probe failed, cutting at the requested times: ${err.message}`)
    return { start, end }
  }
}

// ffmpeg prints NTSC rates rounded ("29.97 fps"); frame stepping drifts a
// frame every few minutes on the rounded value, so map them to the exact one.
const NTSC_RATES = { '23.98': 24000 / 1001, '29.97': 30000 / 1001, '59.94': 60000 / 1001, '119.88': 120000 / 1001 }
const VIDEO_STREAM_LINE = /\bVideo:.*$/m

// Frames per second of the first video stream in a bare -i stream table, from
// its "fps" field (the average rate), else "tbr". Null without a video stream.
export function parseVideoFrameRate(stderr) {
  const line = VIDEO_STREAM_LINE.exec(String(stderr ?? ''))?.[0]
  if (!line) return null
  const match = /([0-9]+(?:\.[0-9]+)?) fps/.exec(line) ?? /([0-9]+(?:\.[0-9]+)?) tbr/.exec(line)
  if (!match) return null
  const rate = NTSC_RATES[match[1]] ?? Number(match[1])
  return rate > 0 ? rate : null
}

// Stream-copy trim argv. -ss before -i is a fast input seek; -t is a duration
// (not -to timestamp) to avoid the -ss/-to interaction differences across
// ffmpeg versions. -map 0 keeps video+audio+subtitles; -nostdin stops ffmpeg
// reading the SSH exec channel; -avoid_negative_ts cleans copy-cut PTS.
//
// A stream copy can only start at a keyframe, so this alone snaps the cut back
// to the preceding one -- see runTrim for how an exact cut is assembled.
export function ffmpegTrimArgs({ input, output, start, duration }) {
  return [
    '-nostdin', '-y',
    '-ss', fmtSecs(start),
    '-i', input,
    '-t', fmtSecs(duration),
    '-c', 'copy', '-map', '0', '-avoid_negative_ts', 'make_zero',
    output,
  ]
}

// "Stream #0:0: Audio: mp3 (mp3float), 48000 Hz, mono, fltp, 128 kb/s"
const AUDIO_STREAM = /:\s*Audio:\s*([A-Za-z0-9_]+)/

export function parseAudioCodec(stderr) {
  return AUDIO_STREAM.exec(String(stderr ?? ''))?.[1] ?? null
}

// How the audio stream is written. Audio needs none of the video keyframe
// work, but a stream copy is only as exact as the codec's packets: mp3, aac
// and opus land within a frame (a few dozen ms) with no generation loss, so
// they copy. Lossless codecs re-encode to themselves -- exact at no cost in
// quality, and flac gets a fresh STREAMINFO duration. Vorbis copies cut on an
// Ogg page and can start a whole second early, so it re-encodes at a quality
// high enough that the second generation is not audible.
export function audioCodecArgs(codec) {
  if (codec === 'flac' || /^pcm_/.test(codec ?? '')) return ['-c:a', codec]
  if (codec === 'vorbis') return ['-c:a', 'libvorbis', '-q:a', '6']
  return []
}

// Audio trim argv. -c copy before the audio codec override keeps cover art
// (an attached mjpeg/png "video" stream) copied as-is.
export function ffmpegAudioTrimArgs({ input, output, start, duration, codecArgs }) {
  return [
    '-nostdin', '-y',
    '-ss', fmtSecs(start),
    '-i', input,
    '-t', fmtSecs(duration),
    '-c', 'copy', ...codecArgs, '-map', '0', '-avoid_negative_ts', 'make_zero',
    output,
  ]
}

async function runAudioTrim({ input, output, start, end, exec, log }) {
  let codecArgs = []
  let degraded = false
  try {
    const probe = await exec(ffmpegStreamProbeArgs({ input }))
    codecArgs = audioCodecArgs(parseAudioCodec(probe.stderr))
  } catch (err) {
    log('warn', `Audio probe failed, stream-copying instead: ${err.message}`)
    degraded = true
  }

  const { code, stderr } = await exec(ffmpegAudioTrimArgs({ input, output, start, duration: end - start, codecArgs }))
  if (code !== 0) return { ok: false, error: stderrTail(stderr) || `ffmpeg exited ${code}` }
  const result = { ok: true, mode: codecArgs.length ? 'reencode' : 'copy' }
  return degraded ? { ...result, degraded } : result
}

// Ask ffmpeg for the keyframes in [start, start+window]. -skip_frame nokey
// makes the decoder drop everything else, so this demuxes rather than decodes;
// -copyts keeps source timestamps so showinfo reports absolute times and -to
// is an absolute source timestamp too.
export function ffmpegKeyframeProbeArgs({ input, start, window }) {
  return [
    '-nostdin', '-hide_banner',
    '-skip_frame', 'nokey',
    '-ss', fmtSecs(start), '-i', input,
    '-copyts', '-to', fmtSecs(start + window),
    '-an', '-sn', '-vf', 'showinfo', '-f', 'null', '-',
  ]
}

const SHOWINFO_PTS = /pts_time:\s*([0-9]+(?:\.[0-9]+)?)/

// Frame times (seconds) out of showinfo stderr -- every frame showinfo saw,
// so keyframes only under the keyframe probe. Only showinfo lines count --
// ffmpeg's own progress lines carry times too.
export function parseKeyframeTimes(stderr) {
  return String(stderr ?? '')
    .split('\n')
    .filter((line) => line.includes('Parsed_showinfo'))
    .map((line) => SHOWINFO_PTS.exec(line))
    .filter(Boolean)
    .map((match) => Number(match[1]))
    .filter((time) => Number.isFinite(time))
    .sort((a, b) => a - b)
}

// A bare -i makes ffmpeg print its banner and the stream table, then exit
// non-zero ("at least one output file must be specified") -- the caller reads
// stderr, not the code. The banner is kept: it carries the version, which
// decides how rotation is written back.
const parseFrameTimes = (stderr) => parseKeyframeTimes(stderr)

export function ffmpegStreamProbeArgs({ input }) {
  return ['-nostdin', '-i', input]
}

// "Stream #0:0[0x1](und): Video: hevc (Main 10) (hvc1 / ...), yuv420p10le(tv), 3840x2160"
const VIDEO_STREAM = /:\s*Video:\s*([A-Za-z0-9_]+)[^,]*,\s*([A-Za-z0-9]+)/

export function parseVideoStreamInfo(stderr) {
  const match = VIDEO_STREAM.exec(String(stderr ?? ''))
  return match ? { codec: match[1], pixFmt: match[2] } : { codec: null, pixFmt: null }
}

// Encoder that reproduces a source codec, so the re-encoded head and the
// stream-copied tail can be glued together with -c copy. A codec that is not
// listed here gets no smart trim -- an exact cut is not worth transcoding the
// file into a different codec.
const ENCODERS = {
  h264:       { encoder: 'libx264',    options: ['-crf', '18', '-preset', 'veryfast', '-bf', '0'] },
  hevc:       { encoder: 'libx265',    options: ['-crf', '20', '-preset', 'veryfast', '-bf', '0'] },
  mpeg4:      { encoder: 'mpeg4',      options: ['-q:v', '3'] },
  mpeg2video: { encoder: 'mpeg2video', options: ['-q:v', '3'] },
}

export function encoderForCodec(codec) {
  return ENCODERS[String(codec ?? '')] ?? null
}

// Decide how to cut. 'copy' is the lossless single-pass cut (the cut point is
// already a keyframe, or nothing better is possible); 'smart' re-encodes
// [start, splitAt) and copies the rest; 'reencode' re-encodes the selection
// because no keyframe falls inside it.
export function planTrim({ start, end, keyframes, encoder, tolerance = KEYFRAME_TOLERANCE }) {
  const onKeyframe = keyframes.find((time) => Math.abs(time - start) <= tolerance)
  if (onKeyframe !== undefined) return { mode: 'copy', at: onKeyframe }
  if (!encoder) return { mode: 'copy' }

  const splitAt = keyframes.find((time) => time > start + tolerance && time < end - tolerance)
  return splitAt === undefined ? { mode: 'reencode' } : { mode: 'smart', splitAt }
}

// MPEG-TS is the join format: it carries the codec parameter sets in-band, so
// the re-encoded head and the copied tail can each keep their own -- glue them
// as MP4 and the tail decodes against the head's parameter sets and falls
// apart. -muxdelay/-muxpreload 0 drop the muxer's default startup offset so
// the segments meet exactly.
const SEGMENT_MUX = ['-muxdelay', '0', '-muxpreload', '0', '-f', 'mpegts']

// Re-encode [start, end) exactly. The -ss before -i is a fast seek that lands
// on the keyframe at or before start; -copyts then keeps the source timeline
// so the output-side -ss/-to cut on the exact frame. -c copy first and -c:v
// after it re-encodes video only, leaving audio, subtitle and data streams
// untouched. -noautorotate keeps ffmpeg from baking a rotated file's display
// matrix into the pixels, which would leave the re-encoded part transposed
// against the stream-copied part; the rotation is written back instead.
export function ffmpegReencodeArgs({ input, output, start, end, encoder, pixFmt, rotation, segment = false }) {
  return [
    '-nostdin', '-y',
    ...(segment ? [] : rotationIn(rotation)),
    '-noautorotate',
    '-ss', fmtSecs(start), '-copyts', '-i', input,
    '-ss', fmtSecs(start), '-to', fmtSecs(end),
    '-c', 'copy', '-c:v', encoder.encoder, ...encoder.options,
    ...(pixFmt ? ['-pix_fmt', pixFmt] : []),
    '-map', '0',
    ...(segment ? [] : rotationOut(rotation)),
    '-avoid_negative_ts', 'make_zero',
    ...(segment ? SEGMENT_MUX : []),
    output,
  ]
}

// Stream-copied tail segment. -output_ts_offset places it exactly where the
// head ends, so concatenation leaves no stall at the seam.
export function ffmpegTailSegmentArgs({ input, output, start, duration, offset }) {
  return [
    '-nostdin', '-y',
    '-ss', fmtSecs(start), '-i', input,
    '-t', fmtSecs(duration),
    '-c', 'copy', '-map', '0',
    '-output_ts_offset', fmtSecs(offset),
    ...SEGMENT_MUX,
    output,
  ]
}

// Join the segments with the concat protocol (plain byte concatenation of
// transport streams -- no list file to write) and remux into the real
// container. Rotation is re-applied here: a concatenated stream carries no
// display matrix, so without this a phone clip would come out sideways.
export function ffmpegConcatArgs({ segments, output, rotation }) {
  return [
    '-nostdin', '-y',
    ...rotationIn(rotation),
    '-i', `concat:${segments.join('|')}`,
    '-c', 'copy', '-map', '0',
    ...rotationOut(rotation),
    '-avoid_negative_ts', 'make_zero',
    output,
  ]
}

// Sibling of a path with a suffix before the extension: /v/x.mp4 -> /v/x-head.ts
// The dot must not be the first character of the name: the temp files this runs
// on are hidden (".winraid-trim-123"), and treating that dot as an extension
// separator would put the segments next to the directory instead of inside it.
function sibling(path, suffix, ext) {
  const dot = path.lastIndexOf('.')
  const slash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'))
  const hasExt = dot > slash + 1
  return (hasExt ? path.slice(0, dot) : path) + suffix + (ext ?? (hasExt ? path.slice(dot) : ''))
}

const stderrTail = (stderr) => (stderr || '').trim().split('\n').slice(-3).join(' ').slice(0, 400)

// Cut [start, end) out of input, exactly on the requested frame.
//
// A stream copy can only begin at a keyframe, so an exact cut re-encodes the
// fragment from the cut point to the next keyframe and stream-copies the rest,
// then glues the two through MPEG-TS -- a fraction of a second is re-encoded,
// the bulk stays untouched. Everything the exact path needs may be missing (an
// exotic codec, an ffmpeg without the encoder, a stream MPEG-TS cannot carry),
// so every failure short of the final copy degrades to the plain
// keyframe-snapped cut rather than leaving the user with nothing.
//
// Effects are injected so the same routine drives the NAS (SSH exec) and the
// local-fallback (spawn) paths: exec(argv) -> { code, stderr } and remove()
// operate on the machine the cut runs on.
export async function runTrim({ input, output, start, end, exec, remove, log = () => {} }) {
  // `keyframe`, when the cut starts on one, is where the copy begins exactly.
  const copyTrim = async (keyframe) => {
    const seek = keyframe === undefined ? start : keyframe + KEYFRAME_SEEK_NUDGE
    const duration = end - (keyframe ?? start)
    const { code, stderr } = await exec(ffmpegTrimArgs({ input, output, start: seek, duration }))
    return code === 0 ? { ok: true, mode: 'copy' } : { ok: false, error: stderrTail(stderr) || `ffmpeg exited ${code}` }
  }

  if (isAudioFile(input)) return runAudioTrim({ input, output, start, end, exec, log })

  ;({ start, end } = await snapToShownFrames({ input, start, end, exec, log }))

  let plan = { mode: 'copy' }
  let encoder = null
  let pixFmt = null
  let rotation = { degrees: 0, modern: true }
  try {
    const probe = await exec(ffmpegStreamProbeArgs({ input }))
    const info = parseVideoStreamInfo(probe.stderr)
    encoder = encoderForCodec(info.codec)
    pixFmt = info.pixFmt
    rotation = { degrees: parseRotation(probe.stderr), modern: supportsDisplayRotation(parseFfmpegProbe(probe.stderr).version) }

    const window = Math.min(end - start, KEYFRAME_WINDOW)
    const keyframes = await exec(ffmpegKeyframeProbeArgs({ input, start, window }))
    plan = planTrim({ start, end, keyframes: parseKeyframeTimes(keyframes.stderr), encoder })
  } catch (err) {
    log('warn', `Keyframe probe failed, cutting on the nearest keyframe instead: ${err.message}`)
    return { ...(await copyTrim()), degraded: true }
  }

  if (plan.mode === 'copy') return copyTrim(plan.at)

  const degrade = async (reason) => {
    log('warn', `Exact cut unavailable, cutting on the nearest keyframe instead: ${reason}`)
    const result = await copyTrim()
    return result.ok ? { ...result, degraded: true } : result
  }

  if (plan.mode === 'reencode') {
    log('info', `No keyframe inside the selection — re-encoding ${(end - start).toFixed(2)}s`)
    const { code, stderr } = await exec(ffmpegReencodeArgs({ input, output, start, end, encoder, pixFmt, rotation }))
    return code === 0 ? { ok: true, mode: 'reencode' } : degrade(stderrTail(stderr) || `ffmpeg exited ${code}`)
  }

  const headPath = sibling(output, '-head', '.ts')
  const tailPath = sibling(output, '-tail', '.ts')
  try {
    const head = await exec(ffmpegReencodeArgs({
      input, output: headPath, start, end: plan.splitAt - HEAD_SEAM_MARGIN, encoder, pixFmt, rotation, segment: true,
    }))
    if (head.code !== 0) return degrade(stderrTail(head.stderr) || `ffmpeg exited ${head.code}`)

    const tail = await exec(ffmpegTailSegmentArgs({
      input, output: tailPath, start: plan.splitAt, duration: end - plan.splitAt, offset: plan.splitAt - start,
    }))
    if (tail.code !== 0) return degrade(stderrTail(tail.stderr) || `ffmpeg exited ${tail.code}`)

    const joined = await exec(ffmpegConcatArgs({ segments: [headPath, tailPath], output, rotation }))
    if (joined.code !== 0) return degrade(stderrTail(joined.stderr) || `ffmpeg exited ${joined.code}`)
    return { ok: true, mode: 'smart' }
  } finally {
    await remove(headPath)
    await remove(tailPath)
  }
}

// Pinned so the bytes a user downloads don't change when upstream
// re-publishes a "latest" alias. Bump this only for a deliberate re-pin, and
// keep every candidate below pointing at the same version.
export const FFMPEG_PINNED_VERSION = '8.1.2'

// Ordered fallback chain for the local-fallback download: the project's own
// mirror first (the only source it controls), then a dated (not `-latest`)
// BtbN autobuild, then gyan.dev's versioned package as a last resort. Every
// URL points at a fixed release, never a moving rolling-alias build. All
// three archives nest <build-name>/bin/ffmpeg.exe.
//
// The mirrored archive is repacked to hold only ffmpeg.exe, which is the one
// file kept below - roughly a third the size of the upstream archives, whose
// bundled ffplay/ffprobe/docs are downloaded and discarded. The third-party
// candidates are whatever their publishers ship, so they stay full size.
export const FFMPEG_WIN64_CANDIDATES = [
  'https://github.com/rraspo/winraid-deps/releases/download/ffmpeg-8.1.2/ffmpeg-8.1.2-win64-ffmpeg-only.zip',
  'https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-08-16-13-00/ffmpeg-n8.1.2-44-g7c533d0f86-win64-gpl-8.1.zip',
  'https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-8.1.2-essentials_build.zip',
]

// SHA-256 of each candidate archive as its publisher states it (the digest
// GitHub records for a release asset, matched against the downloaded bytes).
// A candidate with no entry has no publisher checksum, and an archive that
// cannot be verified is not installed. Re-pinning the version means
// re-pinning these.
export const FFMPEG_WIN64_SHA256 = {
  'https://github.com/rraspo/winraid-deps/releases/download/ffmpeg-8.1.2/ffmpeg-8.1.2-win64-ffmpeg-only.zip':
    'ec6343bcab48d94f1c477bdefdcc7f2118a71cb5fe64814f9f45688581969f59',
}

export function probeFfmpegCommand() {
  return 'ffmpeg -version'
}

export function parseFfmpegProbe(stdout) {
  const m = /ffmpeg version (\S+)/.exec(String(stdout ?? ''))
  return m ? { available: true, version: m[1] } : { available: false }
}
