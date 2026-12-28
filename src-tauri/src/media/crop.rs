//! Spatial video crop (`runCrop` in `electron/video-crop.js`).

use std::ops::ControlFlow;

use serde_json::Value;

use crate::desktop::logger::LogLevel;

use super::ffmpeg::{
    crop_args, encoder_for_codec, parse_duration, parse_video_stream_info, stderr_tail, stream_probe_args, CropRect,
    FALLBACK_ENCODER,
};
use super::ffmpeg_host::{FfmpegHost, FfmpegRun, LogFn, RunnerError};
use super::trim::{EditFailure, FractionSink};

/// A crop rectangle from the renderer: an object with `x`, `y`, `width`,
/// `height`, each a JSON number with no fraction (`1280.0` counts) and not
/// negative, `width` and `height` at least 2 (too small to encode). Anything
/// else (missing field, string, fraction, negative, not an object) is `None`.
pub fn parse_crop_rect(value: &Value) -> Option<CropRect> {
    let whole = |field: &str| {
        let number = value.get(field)?.as_f64()?;
        (number >= 0.0 && number.fract() == 0.0 && number <= f64::from(u32::MAX)).then_some(number as u32)
    };
    let rect = CropRect { x: whole("x")?, y: whole("y")?, width: whole("width")?, height: whole("height")? };
    (rect.width >= 2 && rect.height >= 2).then_some(rect)
}

/// Crops `input` to `rect` into `output`, re-encoding the video and copying
/// every other stream.
///
/// One stream probe first ([`super::ffmpeg::stream_probe_args`]) picks the
/// encoder for the source codec ([`super::ffmpeg::encoder_for_codec`]) and
/// the pixel format; no encoder for the codec, or a probe that cannot run
/// (log a warning containing the failure), uses
/// [`super::ffmpeg::FALLBACK_ENCODER`] with pixel format `yuv420p`. Then one
/// [`super::ffmpeg::crop_args`] run. A non-zero exit is `Failed` with
/// [`super::ffmpeg::stderr_tail`] or `ffmpeg exited <code>`.
///
/// Progress: the probe's `Duration` ([`super::ffmpeg::parse_duration`]) is
/// the total, so `seconds processed / duration` reports through
/// `on_fraction`, clamped to 0..=1; with no duration nothing is reported. A
/// `Break` is [`EditFailure::Canceled`].
pub async fn run_crop<H: FfmpegHost>(
    host: &H,
    input: &str,
    output: &str,
    rect: CropRect,
    log: LogFn<'_>,
    on_fraction: FractionSink<'_>,
) -> Result<(), EditFailure> {
    let mut encoder = None;
    let mut pix_fmt = None;
    let mut duration = None;
    match host.run(&stream_probe_args(input), &mut |_| ControlFlow::Continue(())).await {
        Ok(probe) => {
            let info = parse_video_stream_info(&probe.stderr);
            encoder = encoder_for_codec(info.codec.as_deref());
            pix_fmt = info.pix_fmt;
            duration = parse_duration(&probe.stderr).filter(|seconds| *seconds > 0.0);
        }
        Err(RunnerError::Canceled) => return Err(EditFailure::Canceled),
        Err(RunnerError::Failed(message)) => {
            log(LogLevel::Warn, &format!("Stream probe failed, cropping with the fallback encoder instead: {message}"));
        }
    }
    let (encoder, pix_fmt) = match encoder {
        Some(encoder) => (encoder, pix_fmt),
        None => (FALLBACK_ENCODER, Some("yuv420p".to_string())),
    };

    let args = crop_args(input, output, rect, encoder, pix_fmt.as_deref());
    let mut on_progress = |seconds: f64| match duration {
        Some(total) => on_fraction((seconds / total).clamp(0.0, 1.0)),
        None => ControlFlow::Continue(()),
    };
    match host.run(&args, &mut on_progress).await {
        Ok(FfmpegRun { code: 0, .. }) => Ok(()),
        Ok(run) => {
            let tail = stderr_tail(&run.stderr);
            Err(EditFailure::Failed(if tail.is_empty() { format!("ffmpeg exited {}", run.code) } else { tail }))
        }
        Err(RunnerError::Canceled) => Err(EditFailure::Canceled),
        Err(RunnerError::Failed(message)) => Err(EditFailure::Failed(message)),
    }
}
