//! Trimming a video or audio file exactly on the requested frame
//! (`runTrim` and its helpers in `electron/video-trim.js`).
//!
//! A stream copy can only begin at a keyframe, so an exact cut re-encodes the
//! fragment from the cut point to the next keyframe and stream-copies the
//! rest, then glues the two through MPEG-TS. Everything the exact path needs
//! may be missing (an exotic codec, an ffmpeg without the encoder, a stream
//! MPEG-TS cannot carry), so every failure short of the final copy degrades
//! to the plain keyframe-snapped cut instead of leaving the user with
//! nothing.

use super::ffmpeg::Encoder;
use super::ffmpeg_host::{FfmpegHost, LogFn};

/// How far a cut point may sit from a keyframe and still count as on it (10
/// ms, under half a frame at 60 fps).
pub const KEYFRAME_TOLERANCE: f64 = 0.01;

/// How far past the cut point to look for the next keyframe (seconds). A GOP
/// longer than this re-encodes the whole selection.
pub const KEYFRAME_WINDOW: f64 = 30.0;

/// Audio extensions (`isAudioFile`): mp3, flac, wav, aac, ogg, m4a, opus,
/// case-insensitive, by the last `.` of the path.
pub fn is_audio_path(_path: &str) -> bool {
    todo!("recognise audio files")
}

/// How a cut is made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrimPlan {
    /// One stream copy. `at` is the keyframe the cut starts on, when it does.
    Copy { at: Option<f64> },
    /// Re-encode `[start, split_at)` and copy the rest.
    Smart { split_at: f64 },
    /// Re-encode the whole selection: no keyframe falls inside it.
    Reencode,
}

/// Decides how to cut `[start, end)` given the keyframes found after `start`:
///
/// - a keyframe within `tolerance` of `start` (either side): `Copy { at:
///   Some(that keyframe) }`;
/// - else, with no encoder for the codec: `Copy { at: None }`;
/// - else the first keyframe strictly inside `(start + tolerance, end -
///   tolerance)`: `Smart { split_at }`;
/// - else `Reencode`.
pub fn plan_trim(_start: f64, _end: f64, _keyframes: &[f64], _encoder: Option<Encoder>, _tolerance: f64) -> TrimPlan {
    todo!("plan the trim")
}

/// The cut moved onto frames the preview showed: the start becomes the last
/// frame at or before `start`; the end becomes the midpoint between the last
/// frame at or before `end` and the next frame (ffmpeg keeps a frame that
/// starts exactly on the end time, so the end sits half a frame clear of
/// both). A time no probed frame brackets is kept as given.
pub fn snap_cut_to_frames(_start: f64, _end: f64, _start_frames: &[f64], _end_frames: &[f64]) -> (f64, f64) {
    todo!("snap the cut to frames")
}

/// A sibling of `path` with `suffix` before the extension (and the extension
/// replaced by `ext` when given): `/v/x.mp4` + `-head` + `.ts` is
/// `/v/x-head.ts`. A leading dot of the file name is not an extension
/// separator: `/v/.winraid-trim-1234` + `-head` + `.ts` is
/// `/v/.winraid-trim-1234-head.ts`. A dot in a folder name is never one
/// either, and `\` separates folders as well as `/`.
pub fn sibling_path(_path: &str, _suffix: &str, _ext: Option<&str>) -> String {
    todo!("name a sibling file")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimMode {
    Copy,
    Smart,
    Reencode,
}

/// `{ ok: true, mode, degraded? }` of the JS routine. `degraded` is true when
/// the exact cut could not be made and a keyframe-snapped copy was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimOutcome {
    pub mode: TrimMode,
    pub degraded: bool,
}

/// Why an edit routine stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditFailure {
    /// ffmpeg ran and failed, or could not run: the message the user sees
    /// ([`super::ffmpeg::stderr_tail`], or `ffmpeg exited <code>` when stderr
    /// is empty).
    Failed(String),
    /// The progress sink asked to stop. Never turned into a degraded result.
    Canceled,
}

#[derive(Debug, Clone, Copy)]
pub struct TrimJob<'a> {
    pub input: &'a str,
    pub output: &'a str,
    pub start: f64,
    pub end: f64,
}

/// Receives the fraction (0 to 1) of an edit done so far; `Break` cancels.
pub type FractionSink<'a> = &'a mut (dyn FnMut(f64) -> std::ops::ControlFlow<()> + Send);

/// Cuts `[start, end)` out of the input into the output.
///
/// Audio (by [`is_audio_path`] of the input): one stream probe
/// ([`super::ffmpeg::stream_probe_args`]) picks the codec arguments, then one
/// cut ([`super::ffmpeg::audio_trim_args`]); mode `Reencode` when codec
/// arguments were added, else `Copy`; a failing probe cuts as a stream copy
/// with `degraded: true`; a failing cut is `Failed`.
///
/// Video, in this order of ffmpeg runs:
///
/// 1. Two frame probes ([`super::ffmpeg::frame_probe_args`], at `start` then
///    at `end`) and [`snap_cut_to_frames`]; a failing probe (the run itself
///    failing) logs a warning and keeps the requested times.
/// 2. The stream probe, then the keyframe probe with window `min(end - start,
///    KEYFRAME_WINDOW)` from the snapped start, then [`plan_trim`] with
///    [`KEYFRAME_TOLERANCE`]. The source rotation is the stream table's
///    ([`super::ffmpeg::parse_rotation`]); its era comes from the banner's
///    version ([`super::ffmpeg::supports_display_rotation`]). If either probe
///    run fails, log a warning containing the failure and make the plain
///    copy of step 3 with `degraded: true`.
/// 3. `Copy`: one [`super::ffmpeg::trim_args`] run. Seek is `at +
///    KEYFRAME_SEEK_NUDGE` when the cut starts on a keyframe, else `start`;
///    duration is `end - at` (or `end - start`).
/// 4. `Reencode`: log an info line, one [`super::ffmpeg::reencode_args`] run
///    straight into the output (not a segment).
/// 5. `Smart`: head ([`super::ffmpeg::reencode_args`], segment, output
///    `sibling_path(output, "-head", ".ts")`, ending at `split_at -
///    HEAD_SEAM_MARGIN`), tail ([`super::ffmpeg::tail_segment_args`] from
///    `split_at` for `end - split_at`, offset `split_at - start`, output
///    `-tail.ts`), then [`super::ffmpeg::concat_args`] into the output. The
///    head and tail files are removed through the host afterwards, whatever
///    happened.
/// 6. Any re-encode, segment or concat run that exits non-zero (or cannot run)
///    degrades: log a warning containing its stderr tail, make the plain
///    copy from the (snapped) start; `degraded: true`. Only when that copy
///    fails too is the result `Failed` with its message.
///
/// A plain copy that fails is `Failed` with [`super::ffmpeg::stderr_tail`] or
/// `ffmpeg exited <code>`.
///
/// Progress: each cut run reports through `on_fraction` as `seconds
/// processed / that run's expected seconds`, mapped into the edit's overall
/// 0..=1 (a single copy run of 5 s reporting 2.5 s is 0.5). Fractions never
/// decrease and never leave 0..=1. Probes report nothing. A `Break` from the
/// sink is [`EditFailure::Canceled`] at once: no degrading, the segment files
/// removed, no further run.
pub async fn run_trim<H: FfmpegHost>(
    _host: &H,
    _job: TrimJob<'_>,
    _log: LogFn<'_>,
    _on_fraction: FractionSink<'_>,
) -> Result<TrimOutcome, EditFailure> {
    todo!("run the trim")
}
