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

use std::ops::ControlFlow;

use crate::desktop::logger::LogLevel;

use super::ffmpeg::{
    audio_codec_args, audio_trim_args, concat_args, encoder_for_codec, frame_probe_args, keyframe_probe_args,
    parse_audio_codec, parse_ffmpeg_probe, parse_keyframe_times, parse_rotation, parse_video_stream_info,
    reencode_args, stderr_tail, stream_probe_args, supports_display_rotation, tail_segment_args, trim_args, Encoder,
    ReencodeJob, Rotation, HEAD_SEAM_MARGIN, KEYFRAME_SEEK_NUDGE,
};
use super::ffmpeg_host::{FfmpegHost, FfmpegRun, LogFn, RunnerError};

/// How far a cut point may sit from a keyframe and still count as on it (10
/// ms, under half a frame at 60 fps).
pub const KEYFRAME_TOLERANCE: f64 = 0.01;

/// How far past the cut point to look for the next keyframe (seconds). A GOP
/// longer than this re-encodes the whole selection.
pub const KEYFRAME_WINDOW: f64 = 30.0;

/// Audio extensions (`isAudioFile`): mp3, flac, wav, aac, ogg, m4a, opus,
/// case-insensitive, by the last `.` of the path.
pub fn is_audio_path(path: &str) -> bool {
    let Some((_, extension)) = path.rsplit_once('.') else { return false };
    matches!(extension.to_ascii_lowercase().as_str(), "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "opus")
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
pub fn plan_trim(start: f64, end: f64, keyframes: &[f64], encoder: Option<Encoder>, tolerance: f64) -> TrimPlan {
    if let Some(on_keyframe) = keyframes.iter().find(|time| (**time - start).abs() <= tolerance) {
        return TrimPlan::Copy { at: Some(*on_keyframe) };
    }
    if encoder.is_none() {
        return TrimPlan::Copy { at: None };
    }
    match keyframes.iter().find(|time| **time > start + tolerance && **time < end - tolerance) {
        Some(split_at) => TrimPlan::Smart { split_at: *split_at },
        None => TrimPlan::Reencode,
    }
}

/// The cut moved onto frames the preview showed: the start becomes the last
/// frame at or before `start`; the end becomes the midpoint between the last
/// frame at or before `end` and the next frame (ffmpeg keeps a frame that
/// starts exactly on the end time, so the end sits half a frame clear of
/// both). A time no probed frame brackets is kept as given.
pub fn snap_cut_to_frames(start: f64, end: f64, start_frames: &[f64], end_frames: &[f64]) -> (f64, f64) {
    let shown_at_start = start_frames.iter().rfind(|time| **time <= start).copied();
    let shown_at_end = end_frames.iter().rfind(|time| **time <= end).copied();
    let after_end = end_frames.iter().find(|time| **time > end).copied();
    let snapped_end = match (shown_at_end, after_end) {
        (Some(shown), Some(after)) => (shown + after) / 2.0,
        _ => end,
    };
    (shown_at_start.unwrap_or(start), snapped_end)
}

/// A sibling of `path` with `suffix` before the extension (and the extension
/// replaced by `ext` when given): `/v/x.mp4` + `-head` + `.ts` is
/// `/v/x-head.ts`. A leading dot of the file name is not an extension
/// separator: `/v/.winraid-trim-1234` + `-head` + `.ts` is
/// `/v/.winraid-trim-1234-head.ts`. A dot in a folder name is never one
/// either, and `\` separates folders as well as `/`.
pub fn sibling_path(path: &str, suffix: &str, ext: Option<&str>) -> String {
    let separator_end = path.rfind(['/', '\\']).map_or(0, |index| index + 1);
    let extension_at = path.rfind('.').filter(|dot| *dot > separator_end);
    let stem = extension_at.map_or(path, |dot| &path[..dot]);
    let extension = ext.unwrap_or_else(|| extension_at.map_or("", |dot| &path[dot..]));
    format!("{stem}{suffix}{extension}")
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
    host: &H,
    job: TrimJob<'_>,
    log: LogFn<'_>,
    on_fraction: FractionSink<'_>,
) -> Result<TrimOutcome, EditFailure> {
    let mut reporter = Reporter { sink: on_fraction, last: 0.0 };
    if is_audio_path(job.input) {
        return run_audio_trim(host, &job, log, &mut reporter).await;
    }

    let (start, end) = snap_to_shown_frames(host, &job, log).await?;
    let cut = Cut { host, input: job.input, output: job.output, start, end };

    let probed = match probe_for_plan(host, &job, start, end).await {
        Ok(probed) => probed,
        Err(Probe::Canceled) => return Err(EditFailure::Canceled),
        Err(Probe::Failed(message)) => {
            log(LogLevel::Warn, &format!("Keyframe probe failed, cutting on the nearest keyframe instead: {message}"));
            cut.copy(None, &mut reporter).await?;
            return Ok(TrimOutcome { mode: TrimMode::Copy, degraded: true });
        }
    };

    match probed.plan {
        TrimPlan::Copy { at } => {
            cut.copy(at, &mut reporter).await?;
            Ok(TrimOutcome { mode: TrimMode::Copy, degraded: false })
        }
        TrimPlan::Reencode => {
            log(LogLevel::Info, &format!("No keyframe inside the selection - re-encoding {:.2}s", end - start));
            let Some(encoder) = probed.encoder else { return Err(EditFailure::Failed("No encoder for this video".to_string())) };
            let args = reencode_args(&ReencodeJob {
                input: job.input,
                output: job.output,
                start,
                end,
                encoder,
                pix_fmt: probed.pix_fmt.as_deref(),
                rotation: probed.rotation,
                segment: false,
            });
            match run_cut(host, &args, Span { offset: 0.0, length: end - start, total: end - start }, &mut reporter).await {
                Step::Done => Ok(TrimOutcome { mode: TrimMode::Reencode, degraded: false }),
                Step::Canceled => Err(EditFailure::Canceled),
                Step::Failed(reason) => cut.degrade(&reason, log, &mut reporter).await,
            }
        }
        TrimPlan::Smart { split_at } => {
            let Some(encoder) = probed.encoder else { return Err(EditFailure::Failed("No encoder for this video".to_string())) };
            let head_path = sibling_path(job.output, "-head", Some(".ts"));
            let tail_path = sibling_path(job.output, "-tail", Some(".ts"));
            let segments = SmartCut { split_at, encoder, pix_fmt: probed.pix_fmt.as_deref(), rotation: probed.rotation };
            let joined = cut.smart(&segments, &head_path, &tail_path, &mut reporter).await;
            host.remove_file(&head_path).await;
            host.remove_file(&tail_path).await;
            match joined {
                Step::Done => Ok(TrimOutcome { mode: TrimMode::Smart, degraded: false }),
                Step::Canceled => Err(EditFailure::Canceled),
                Step::Failed(reason) => cut.degrade(&reason, log, &mut reporter).await,
            }
        }
    }
}

/// The result of one ffmpeg run that made part of the output.
enum Step {
    Done,
    /// Exited non-zero or could not run; carries what the user is shown.
    Failed(String),
    Canceled,
}

enum Probe {
    Canceled,
    Failed(String),
}

/// Maps ffmpeg's seconds into the edit's overall fraction, never backwards.
struct Reporter<'a> {
    sink: FractionSink<'a>,
    last: f64,
}

impl Reporter<'_> {
    fn report(&mut self, fraction: f64) -> ControlFlow<()> {
        self.last = fraction.clamp(0.0, 1.0).max(self.last);
        (self.sink)(self.last)
    }
}

/// Where one run sits in the edit: it covers `length` seconds of `total`,
/// after `offset` seconds already done.
#[derive(Clone, Copy)]
struct Span {
    offset: f64,
    length: f64,
    total: f64,
}

async fn run_cut<H: FfmpegHost>(host: &H, args: &[String], span: Span, reporter: &mut Reporter<'_>) -> Step {
    let mut on_progress = |seconds: f64| {
        let done = span.offset + seconds.clamp(0.0, span.length);
        reporter.report(if span.total > 0.0 { done / span.total } else { 1.0 })
    };
    match host.run(args, &mut on_progress).await {
        Ok(FfmpegRun { code: 0, .. }) => Step::Done,
        Ok(run) => Step::Failed(failure_text(&run)),
        Err(RunnerError::Canceled) => Step::Canceled,
        Err(RunnerError::Failed(message)) => Step::Failed(message),
    }
}

fn failure_text(run: &FfmpegRun) -> String {
    let tail = stderr_tail(&run.stderr);
    if tail.is_empty() {
        format!("ffmpeg exited {}", run.code)
    } else {
        tail
    }
}

fn into_result(step: Step) -> Result<(), EditFailure> {
    match step {
        Step::Done => Ok(()),
        Step::Failed(message) => Err(EditFailure::Failed(message)),
        Step::Canceled => Err(EditFailure::Canceled),
    }
}

/// A probe: its stderr is what matters, not its exit code (a bare `-i` exits
/// non-zero).
async fn probe<H: FfmpegHost>(host: &H, args: &[String]) -> Result<FfmpegRun, Probe> {
    match host.run(args, &mut |_| ControlFlow::Continue(())).await {
        Ok(run) => Ok(run),
        Err(RunnerError::Canceled) => Err(Probe::Canceled),
        Err(RunnerError::Failed(message)) => Err(Probe::Failed(message)),
    }
}

/// The cut moved onto the frames the preview showed. A frame probe that
/// cannot run keeps the requested times.
async fn snap_to_shown_frames<H: FfmpegHost>(
    host: &H,
    job: &TrimJob<'_>,
    log: LogFn<'_>,
) -> Result<(f64, f64), EditFailure> {
    let frames_at = |at: f64| async move {
        probe(host, &frame_probe_args(job.input, at)).await.map(|run| parse_keyframe_times(&run.stderr))
    };
    let start_frames = match frames_at(job.start).await {
        Ok(frames) => frames,
        Err(Probe::Canceled) => return Err(EditFailure::Canceled),
        Err(Probe::Failed(message)) => return Ok(frame_probe_failed(log, &message, job)),
    };
    let end_frames = match frames_at(job.end).await {
        Ok(frames) => frames,
        Err(Probe::Canceled) => return Err(EditFailure::Canceled),
        Err(Probe::Failed(message)) => return Ok(frame_probe_failed(log, &message, job)),
    };
    Ok(snap_cut_to_frames(job.start, job.end, &start_frames, &end_frames))
}

fn frame_probe_failed(log: LogFn<'_>, message: &str, job: &TrimJob<'_>) -> (f64, f64) {
    log(LogLevel::Warn, &format!("Frame probe failed, cutting at the requested times: {message}"));
    (job.start, job.end)
}

struct Probed {
    plan: TrimPlan,
    encoder: Option<Encoder>,
    pix_fmt: Option<String>,
    rotation: Rotation,
}

/// The stream probe, then the keyframe probe, then the plan.
async fn probe_for_plan<H: FfmpegHost>(host: &H, job: &TrimJob<'_>, start: f64, end: f64) -> Result<Probed, Probe> {
    let streams = probe(host, &stream_probe_args(job.input)).await?;
    let info = parse_video_stream_info(&streams.stderr);
    let encoder = encoder_for_codec(info.codec.as_deref());
    let rotation = Rotation {
        degrees: parse_rotation(&streams.stderr),
        modern: supports_display_rotation(parse_ffmpeg_probe(&streams.stderr).version.as_deref()),
    };
    let window = (end - start).min(KEYFRAME_WINDOW);
    let keyframes = probe(host, &keyframe_probe_args(job.input, start, window)).await?;
    let plan = plan_trim(start, end, &parse_keyframe_times(&keyframes.stderr), encoder, KEYFRAME_TOLERANCE);
    Ok(Probed { plan, encoder, pix_fmt: info.pix_fmt, rotation })
}

/// One snapped cut of one input into one output.
struct Cut<'a, H: FfmpegHost> {
    host: &'a H,
    input: &'a str,
    output: &'a str,
    start: f64,
    end: f64,
}

struct SmartCut<'a> {
    split_at: f64,
    encoder: Encoder,
    pix_fmt: Option<&'a str>,
    rotation: Rotation,
}

impl<H: FfmpegHost> Cut<'_, H> {
    /// The plain stream copy. `keyframe`, when the cut starts on one, is where
    /// the copy begins exactly.
    async fn copy(&self, keyframe: Option<f64>, reporter: &mut Reporter<'_>) -> Result<(), EditFailure> {
        let seek = keyframe.map_or(self.start, |at| at + KEYFRAME_SEEK_NUDGE);
        let duration = self.end - keyframe.unwrap_or(self.start);
        let args = trim_args(self.input, self.output, seek, duration);
        into_result(run_cut(self.host, &args, Span { offset: 0.0, length: duration, total: duration }, reporter).await)
    }

    /// Gives up the exact cut: a copy from the snapped start.
    async fn degrade(&self, reason: &str, log: LogFn<'_>, reporter: &mut Reporter<'_>) -> Result<TrimOutcome, EditFailure> {
        log(LogLevel::Warn, &format!("Exact cut unavailable, cutting on the nearest keyframe instead: {reason}"));
        self.copy(None, reporter).await?;
        Ok(TrimOutcome { mode: TrimMode::Copy, degraded: true })
    }

    /// Head re-encoded, tail copied, both glued through MPEG-TS.
    async fn smart(&self, smart: &SmartCut<'_>, head_path: &str, tail_path: &str, reporter: &mut Reporter<'_>) -> Step {
        let head_end = smart.split_at - HEAD_SEAM_MARGIN;
        let head_length = head_end - self.start;
        let tail_length = self.end - smart.split_at;
        let total = head_length + tail_length;

        let head = reencode_args(&ReencodeJob {
            input: self.input,
            output: head_path,
            start: self.start,
            end: head_end,
            encoder: smart.encoder,
            pix_fmt: smart.pix_fmt,
            rotation: smart.rotation,
            segment: true,
        });
        match run_cut(self.host, &head, Span { offset: 0.0, length: head_length, total }, reporter).await {
            Step::Done => {}
            other => return other,
        }
        let tail = tail_segment_args(self.input, tail_path, smart.split_at, tail_length, smart.split_at - self.start);
        match run_cut(self.host, &tail, Span { offset: head_length, length: tail_length, total }, reporter).await {
            Step::Done => {}
            other => return other,
        }
        let joined = concat_args(&[head_path.to_string(), tail_path.to_string()], self.output, smart.rotation);
        match self.host.run(&joined, &mut |_| ControlFlow::Continue(())).await {
            Ok(FfmpegRun { code: 0, .. }) => Step::Done,
            Ok(run) => Step::Failed(failure_text(&run)),
            Err(RunnerError::Canceled) => Step::Canceled,
            Err(RunnerError::Failed(message)) => Step::Failed(message),
        }
    }
}

/// Audio needs none of the video keyframe work: one probe picks the codec
/// arguments, one run cuts.
async fn run_audio_trim<H: FfmpegHost>(
    host: &H,
    job: &TrimJob<'_>,
    log: LogFn<'_>,
    reporter: &mut Reporter<'_>,
) -> Result<TrimOutcome, EditFailure> {
    let (codec_args, degraded) = match probe(host, &stream_probe_args(job.input)).await {
        Ok(run) => (audio_codec_args(parse_audio_codec(&run.stderr).as_deref()), false),
        Err(Probe::Canceled) => return Err(EditFailure::Canceled),
        Err(Probe::Failed(message)) => {
            log(LogLevel::Warn, &format!("Audio probe failed, stream-copying instead: {message}"));
            (Vec::new(), true)
        }
    };
    let duration = job.end - job.start;
    let args = audio_trim_args(job.input, job.output, job.start, duration, &codec_args);
    into_result(run_cut(host, &args, Span { offset: 0.0, length: duration, total: duration }, reporter).await)?;
    Ok(TrimOutcome { mode: if codec_args.is_empty() { TrimMode::Copy } else { TrimMode::Reencode }, degraded })
}
