//! Spatial video crop (`runCrop` in `electron/video-crop.js`).

use serde_json::Value;

use super::ffmpeg::CropRect;
use super::ffmpeg_host::{FfmpegHost, LogFn};
use super::trim::{EditFailure, FractionSink};

/// A crop rectangle from the renderer: an object with `x`, `y`, `width`,
/// `height`, each a JSON number with no fraction (`1280.0` counts) and not
/// negative, `width` and `height` at least 2 (too small to encode). Anything
/// else (missing field, string, fraction, negative, not an object) is `None`.
pub fn parse_crop_rect(_value: &Value) -> Option<CropRect> {
    todo!("validate the crop rectangle")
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
    _host: &H,
    _input: &str,
    _output: &str,
    _rect: CropRect,
    _log: LogFn<'_>,
    _on_fraction: FractionSink<'_>,
) -> Result<(), EditFailure> {
    todo!("run the crop")
}
