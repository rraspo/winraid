//! ffmpeg argument lists and output parsers: pure functions that mirror, byte
//! for byte, `electron/video-trim.js`, `video-rotate.js` and `video-crop.js`.
//! An argument list is what a local spawn takes as argv; a server edit
//! renders the same list as one SSH exec line with [`shell_from_args`].

use crate::remote::shell_quote::{sh_quote, ShellQuoteError};

/// The ffmpeg build downloaded for local edits. Every candidate URL in
/// [`FFMPEG_WIN64_CANDIDATES`] carries this version.
pub const FFMPEG_PINNED_VERSION: &str = "8.1.2";

/// One place the local ffmpeg can be downloaded from, with the SHA-256 its
/// archive must have. A source is only ever used with a pin: the archive's
/// binary is run afterwards, so an unverified download would run anything the
/// server returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FfmpegCandidate {
    pub url: &'static str,
    /// Lowercase or uppercase hex SHA-256 of the archive.
    pub sha256: &'static str,
}

/// Where the local ffmpeg is downloaded from: the project's own mirror of a
/// fixed release, pinned to its digest. Never a moving alias.
pub const FFMPEG_WIN64_CANDIDATES: [FfmpegCandidate; 1] = [FfmpegCandidate {
    url: "https://github.com/rraspo/winraid-deps/releases/download/ffmpeg-8.1.2/ffmpeg-8.1.2-win64-ffmpeg-only.zip",
    sha256: "ec6343bcab48d94f1c477bdefdcc7f2118a71cb5fe64814f9f45688581969f59",
}];

/// How far either side of a cut point the frame probe reads.
pub const FRAME_PROBE_MARGIN: f64 = 0.5;
/// A stream copy that starts on a keyframe seeks this far past it.
pub const KEYFRAME_SEEK_NUDGE: f64 = 0.001;
/// The re-encoded head ends this far before the keyframe the tail starts on.
pub const HEAD_SEAM_MARGIN: f64 = 0.002;

/// The arguments the segment muxer adds: MPEG-TS carries the codec parameter
/// sets in-band, so a re-encoded head and a copied tail can each keep their
/// own; the zero delay and preload drop the muxer's startup offset so the
/// segments meet exactly.
const SEGMENT_MUX: [&str; 6] = ["-muxdelay", "0", "-muxpreload", "0", "-f", "mpegts"];

fn owned(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

/// Seconds as ffmpeg's `-ss`/`-t`/`-to` take them: plain seconds with three
/// decimals, rounded DOWN (`floor(n * 1000 + 1e-6) / 1000`): a cut point
/// sits on a frame's own timestamp and rounding it up would drop the frame,
/// while the micro-offset absorbs float noise (`2.0999999999999996` is
/// `2.100`, `0.066733` is `0.066`).
pub fn fmt_secs(seconds: f64) -> String {
    // Adding zero turns a negative zero into a plain one.
    format!("{:.3}", (seconds * 1000.0 + 1e-6).floor() / 1000.0 + 0.0)
}

/// An argv as one SSH exec line: `ffmpeg` then each argument, bare when it
/// matches `^[A-Za-z0-9_.,:+=/@-]+$`, otherwise single-quoted with
/// [`crate::remote::shell_quote::sh_quote`] (which refuses control
/// characters, hence the error).
pub fn shell_from_args(args: &[String]) -> Result<String, ShellQuoteError> {
    let is_bare = |argument: &str| {
        !argument.is_empty()
            && argument.chars().all(|character| character.is_ascii_alphanumeric() || "_.,:+=/@-".contains(character))
    };
    let mut line = String::from("ffmpeg");
    for argument in args {
        line.push(' ');
        if is_bare(argument) {
            line.push_str(argument);
        } else {
            line.push_str(&sh_quote(argument)?);
        }
    }
    Ok(line)
}

/// An encoder that reproduces a source codec, so a re-encoded head and a
/// stream-copied tail can be glued with `-c copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoder {
    pub encoder: &'static str,
    pub options: &'static [&'static str],
}

/// `h264` -> libx264 `-crf 18 -preset veryfast -bf 0`; `hevc` -> libx265
/// `-crf 20 -preset veryfast -bf 0`; `mpeg4` -> mpeg4 `-q:v 3`; `mpeg2video`
/// -> mpeg2video `-q:v 3`. Anything else, and `None`, has no encoder.
pub fn encoder_for_codec(codec: Option<&str>) -> Option<Encoder> {
    match codec? {
        "h264" => Some(FALLBACK_ENCODER),
        "hevc" => Some(Encoder { encoder: "libx265", options: &["-crf", "20", "-preset", "veryfast", "-bf", "0"] }),
        "mpeg4" => Some(Encoder { encoder: "mpeg4", options: &["-q:v", "3"] }),
        "mpeg2video" => Some(Encoder { encoder: "mpeg2video", options: &["-q:v", "3"] }),
        _ => None,
    }
}

/// The target when a crop's source codec has no encoder: libx264 with the h264
/// options above.
pub const FALLBACK_ENCODER: Encoder = Encoder {
    encoder: "libx264",
    options: &["-crf", "18", "-preset", "veryfast", "-bf", "0"],
};

/// The absolute clockwise rotation to stamp on an output, and whether the
/// ffmpeg writes it as display-matrix side data (5.1 and later) or as the
/// legacy per-stream `rotate` tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rotation {
    pub degrees: u32,
    pub modern: bool,
}

/// `Rotation { degrees: 0, modern: true }`: nothing to restore.
pub const NO_ROTATION: Rotation = Rotation { degrees: 0, modern: true };

/// ffmpeg 5.1 added `-display_rotation`. True from 5.1; a version with no
/// parsable `major.minor` (a git snapshot `N-113007-g...`, none reported) is
/// assumed modern. `n6.0` and `7.1-essentials_build-www.gyan.dev` are modern,
/// `4.4.1-0ubuntu1` and `5.0.2` are not.
pub fn supports_display_rotation(version: Option<&str>) -> bool {
    let Some(version) = version else { return true };
    let bytes = version.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let major_end = digits_end(bytes, index);
        if bytes.get(major_end) == Some(&b'.') && bytes.get(major_end + 1).is_some_and(u8::is_ascii_digit) {
            let minor_end = digits_end(bytes, major_end + 1);
            let major: u64 = version[index..major_end].parse().unwrap_or(u64::MAX);
            let minor: u64 = version[major_end + 1..minor_end].parse().unwrap_or(u64::MAX);
            return major > 5 || (major == 5 && minor >= 1);
        }
        index = major_end;
    }
    true
}

/// The index just past the run of ASCII digits that starts at `from`.
fn digits_end(bytes: &[u8], from: usize) -> usize {
    from + bytes[from..].iter().take_while(|byte| byte.is_ascii_digit()).count()
}

/// The file's current clockwise rotation out of `ffmpeg -i` stderr. A display
/// matrix (`displaymatrix: rotation of -90.00 degrees` or, from ffmpeg 8.1,
/// `Display Matrix: rotation of ...`, case-insensitive) is counter-clockwise
/// positive, so it is negated; it wins over the legacy `rotate : 90` tag,
/// which is already clockwise. Normalised to 0..=359; 0 when neither is there.
pub fn parse_rotation(stderr: &str) -> u32 {
    let text = stderr.to_ascii_lowercase();
    if let Some(counter_clockwise) = display_matrix_rotation(&text) {
        return normalize_degrees(-counter_clockwise);
    }
    legacy_rotate_tag(&text).map_or(0, normalize_degrees)
}

fn normalize_degrees(degrees: f64) -> u32 {
    (degrees.rem_euclid(360.0).round() as u32) % 360
}

/// `display\s*matrix\s*:\s*rotation of (-?\d+(\.\d+)?) degrees`, on lowercase text.
fn display_matrix_rotation(text: &str) -> Option<f64> {
    let mut from = 0;
    while let Some(found) = text[from..].find("display") {
        let after_display = from + found + "display".len();
        from = after_display;
        let rest = text[after_display..].trim_start();
        let Some(rest) = rest.strip_prefix("matrix") else { continue };
        let Some(rest) = rest.trim_start().strip_prefix(':') else { continue };
        let Some(rest) = rest.trim_start().strip_prefix("rotation of ") else { continue };
        if let Some((number, tail)) = signed_decimal(rest) {
            if tail.starts_with(" degrees") {
                return number.parse().ok();
            }
        }
    }
    None
}

/// `rotate\s*:\s*(-?\d+)`, on lowercase text.
fn legacy_rotate_tag(text: &str) -> Option<f64> {
    let mut from = 0;
    while let Some(found) = text[from..].find("rotate") {
        let after = from + found + "rotate".len();
        from = after;
        let Some(rest) = text[after..].trim_start().strip_prefix(':') else { continue };
        let rest = rest.trim_start();
        let digits_from = usize::from(rest.starts_with('-'));
        let digits = rest[digits_from..].bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            return rest[..digits_from + digits].parse().ok();
        }
    }
    None
}

/// `-?\d+(\.\d+)?` at the start of `text`: the number and what follows it.
fn signed_decimal(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let start = usize::from(bytes.first() == Some(&b'-'));
    let whole_end = digits_end(bytes, start);
    if whole_end == start {
        return None;
    }
    let end = if bytes.get(whole_end) == Some(&b'.') && bytes.get(whole_end + 1).is_some_and(u8::is_ascii_digit) {
        digits_end(bytes, whole_end + 1)
    } else {
        whole_end
    };
    Some((&text[..end], &text[end..]))
}

/// `(current + delta) mod 360`.
pub fn combine_rotation(current: u32, delta: u32) -> u32 {
    (current + delta) % 360
}

/// `ffmpeg -nostdin -hide_banner -i '<path>'` with the path single-quoted
/// (fails on a control character): opens the file without transcoding so
/// stderr carries its streams and rotation.
pub fn probe_rotation_command(path: &str) -> Result<String, ShellQuoteError> {
    Ok(format!("ffmpeg -nostdin -hide_banner -i {}", sh_quote(path)?))
}

fn check_degrees(degrees: u32) -> Result<(), String> {
    match degrees {
        0 | 90 | 180 | 270 => Ok(()),
        other => Err(format!("Invalid rotation degrees: {other}")),
    }
}

/// Input-side rotation flags: `["-display_rotation", "<(360 - degrees) mod
/// 360>"]` when `modern`, none otherwise. `degrees` must be 0, 90, 180 or
/// 270, anything else is an error.
pub fn rotation_input_args(rotation: Rotation) -> Result<Vec<String>, String> {
    check_degrees(rotation.degrees)?;
    Ok(if rotation.modern {
        vec!["-display_rotation".to_string(), ((360 - rotation.degrees) % 360).to_string()]
    } else {
        Vec::new()
    })
}

/// Output-side rotation flags: `["-metadata:s:v:0", "rotate=<degrees>"]` when
/// not `modern`, none otherwise. Same validation.
pub fn rotation_output_args(rotation: Rotation) -> Result<Vec<String>, String> {
    check_degrees(rotation.degrees)?;
    Ok(if rotation.modern {
        Vec::new()
    } else {
        vec!["-metadata:s:v:0".to_string(), format!("rotate={}", rotation.degrees)]
    })
}

/// Rotation is only ever restored in a trim, never cleared: an unrotated
/// source needs no flags at all.
fn restore_input_args(rotation: Rotation) -> Vec<String> {
    if rotation.degrees == 0 {
        return Vec::new();
    }
    rotation_input_args(rotation).unwrap_or_default()
}

fn restore_output_args(rotation: Rotation) -> Vec<String> {
    if rotation.degrees == 0 {
        return Vec::new();
    }
    rotation_output_args(rotation).unwrap_or_default()
}

/// The lossless rotate: `-nostdin -y <input flags> -i <input> -c copy -map 0
/// <output flags> <output>`.
pub fn rotate_args(input: &str, output: &str, rotation: Rotation) -> Result<Vec<String>, String> {
    let mut args = owned(&["-nostdin", "-y"]);
    args.extend(rotation_input_args(rotation)?);
    args.extend(owned(&["-i", input, "-c", "copy", "-map", "0"]));
    args.extend(rotation_output_args(rotation)?);
    args.push(output.to_string());
    Ok(args)
}

/// The same as one exec line: `ffmpeg ` and the [`rotate_args`] joined by
/// spaces, where ONLY the input and output arguments are single-quoted (always,
/// even a plain path), every other argument bare. Differs from
/// [`shell_from_args`] on purpose: the Electron build ships this exact text.
pub fn rotate_command(input: &str, output: &str, rotation: Rotation) -> Result<String, String> {
    let mut words = Vec::new();
    for argument in rotate_args(input, output, rotation)? {
        if argument == input || argument == output {
            words.push(sh_quote(&argument).map_err(|error| error.to_string())?);
        } else {
            words.push(argument);
        }
    }
    Ok(format!("ffmpeg {}", words.join(" ")))
}

/// `-nostdin -i <input>`: ffmpeg prints its banner (the version) and stream
/// table to stderr and exits non-zero ("at least one output file must be
/// specified"); callers read stderr, not the exit code.
pub fn stream_probe_args(input: &str) -> Vec<String> {
    owned(&["-nostdin", "-i", input])
}

/// Every frame's timestamp within [`FRAME_PROBE_MARGIN`] of `at`:
/// `-nostdin -hide_banner -ss <max(0, at-0.5)> -i <input> -copyts -to
/// <at+0.5> -an -sn -vf showinfo -f null -`.
pub fn frame_probe_args(input: &str, at: f64) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-hide_banner", "-ss"]);
    args.push(fmt_secs((at - FRAME_PROBE_MARGIN).max(0.0)));
    args.extend(owned(&["-i", input, "-copyts", "-to"]));
    args.push(fmt_secs(at + FRAME_PROBE_MARGIN));
    args.extend(owned(&["-an", "-sn", "-vf", "showinfo", "-f", "null", "-"]));
    args
}

/// The keyframes in `[start, start + window]`: `-nostdin -hide_banner
/// -skip_frame nokey -ss <start> -i <input> -copyts -to <start+window> -an -sn
/// -vf showinfo -f null -`.
pub fn keyframe_probe_args(input: &str, start: f64, window: f64) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-hide_banner", "-skip_frame", "nokey", "-ss"]);
    args.push(fmt_secs(start));
    args.extend(owned(&["-i", input, "-copyts", "-to"]));
    args.push(fmt_secs(start + window));
    args.extend(owned(&["-an", "-sn", "-vf", "showinfo", "-f", "null", "-"]));
    args
}

/// The stream-copy trim: `-nostdin -y -ss <start> -i <input> -t <duration> -c
/// copy -map 0 -avoid_negative_ts make_zero <output>`. (`-t` is a duration,
/// not `-to`, to avoid the `-ss`/`-to` differences across ffmpeg versions.)
pub fn trim_args(input: &str, output: &str, start: f64, duration: f64) -> Vec<String> {
    audio_trim_args(input, output, start, duration, &[])
}

/// The audio trim: like [`trim_args`] with `codec_args` between `-c copy` and
/// `-map 0` (so cover art stays copied).
pub fn audio_trim_args(input: &str, output: &str, start: f64, duration: f64, codec_args: &[String]) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-y", "-ss"]);
    args.push(fmt_secs(start));
    args.extend(owned(&["-i", input, "-t"]));
    args.push(fmt_secs(duration));
    args.extend(owned(&["-c", "copy"]));
    args.extend(codec_args.iter().cloned());
    args.extend(owned(&["-map", "0", "-avoid_negative_ts", "make_zero"]));
    args.push(output.to_string());
    args
}

/// How an audio stream is rewritten: `flac` and `pcm_*` re-encode to
/// themselves (`-c:a <codec>`), `vorbis` to `-c:a libvorbis -q:a 6`, every
/// other codec (and none) is stream-copied (no arguments).
pub fn audio_codec_args(codec: Option<&str>) -> Vec<String> {
    match codec {
        Some(codec) if codec == "flac" || codec.starts_with("pcm_") => owned(&["-c:a", codec]),
        Some("vorbis") => owned(&["-c:a", "libvorbis", "-q:a", "6"]),
        _ => Vec::new(),
    }
}

/// The text after a `: <label>` marker (`Audio:` or `Video:`) in a stream
/// table, for every such marker in order. The colon may be followed by
/// whitespace before the label, as in `Stream #0:0: Audio: mp3`.
fn after_stream_label<'a>(stderr: &'a str, label: &'a str) -> impl Iterator<Item = &'a str> {
    stderr.match_indices(label).filter_map(move |(index, _)| {
        let before = stderr[..index].trim_end();
        before.ends_with(':').then(|| stderr[index + label.len()..].trim_start())
    })
}

/// The leading run of `[A-Za-z0-9_]` and the text after it.
fn word_and_rest(text: &str) -> Option<(&str, &str)> {
    let length = text.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
    (length > 0).then(|| text.split_at(length))
}

/// The first audio stream's codec from a stream table
/// (`Stream #0:0: Audio: mp3 (mp3float), ...` gives `mp3`); an attached
/// cover-art video stream is ignored; `None` without an audio stream.
pub fn parse_audio_codec(stderr: &str) -> Option<String> {
    after_stream_label(stderr, "Audio:").find_map(|rest| word_and_rest(rest).map(|(codec, _)| codec.to_string()))
}

/// What a trim re-encodes with, from the first video stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoStreamInfo {
    pub codec: Option<String>,
    pub pix_fmt: Option<String>,
}

/// `Stream #0:1: Video: hevc (Main 10) (hvc1 / 0x...), yuv420p10le(tv, ...),
/// 3840x2160` gives codec `hevc` and pixel format `yuv420p10le`. Both `None`
/// without a video stream.
pub fn parse_video_stream_info(stderr: &str) -> VideoStreamInfo {
    for rest in after_stream_label(stderr, "Video:") {
        let Some((codec, after_codec)) = word_and_rest(rest) else { continue };
        let Some((_, after_comma)) = after_codec.split_once(',') else { continue };
        let after_comma = after_comma.trim_start();
        let pix_fmt_length = after_comma.bytes().take_while(u8::is_ascii_alphanumeric).count();
        if pix_fmt_length == 0 {
            continue;
        }
        return VideoStreamInfo {
            codec: Some(codec.to_string()),
            pix_fmt: Some(after_comma[..pix_fmt_length].to_string()),
        };
    }
    VideoStreamInfo { codec: None, pix_fmt: None }
}

/// The segment re-encode: re-encodes `[start, end)` exactly. With `segment`
/// the output is an MPEG-TS head (no rotation flags, `-muxdelay 0 -muxpreload
/// 0 -f mpegts` before the output); without it the output is the real
/// container and the source rotation is written back.
///
/// ```text
/// -nostdin -y [rotation input flags unless segment] -noautorotate
/// -ss <start> -copyts -i <input> -ss <start> -to <end>
/// -c copy -c:v <encoder> <encoder options> [-pix_fmt <pix_fmt>] -map 0
/// [rotation output flags unless segment] -avoid_negative_ts make_zero
/// [-muxdelay 0 -muxpreload 0 -f mpegts if segment] <output>
/// ```
///
/// Rotation flags are only written when `rotation.degrees` is not 0.
#[derive(Debug, Clone)]
pub struct ReencodeJob<'a> {
    pub input: &'a str,
    pub output: &'a str,
    pub start: f64,
    pub end: f64,
    pub encoder: Encoder,
    pub pix_fmt: Option<&'a str>,
    pub rotation: Rotation,
    pub segment: bool,
}

pub fn reencode_args(job: &ReencodeJob<'_>) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-y"]);
    if !job.segment {
        args.extend(restore_input_args(job.rotation));
    }
    args.extend(owned(&["-noautorotate", "-ss"]));
    args.push(fmt_secs(job.start));
    args.extend(owned(&["-copyts", "-i", job.input, "-ss"]));
    args.push(fmt_secs(job.start));
    args.push("-to".to_string());
    args.push(fmt_secs(job.end));
    args.extend(owned(&["-c", "copy", "-c:v", job.encoder.encoder]));
    args.extend(owned(job.encoder.options));
    if let Some(pix_fmt) = job.pix_fmt {
        args.extend(owned(&["-pix_fmt", pix_fmt]));
    }
    args.extend(owned(&["-map", "0"]));
    if !job.segment {
        args.extend(restore_output_args(job.rotation));
    }
    args.extend(owned(&["-avoid_negative_ts", "make_zero"]));
    if job.segment {
        args.extend(owned(&SEGMENT_MUX));
    }
    args.push(job.output.to_string());
    args
}

/// The stream-copied tail, placed where the head ends: `-nostdin -y -ss
/// <start> -i <input> -t <duration> -c copy -map 0 -output_ts_offset
/// <offset> -muxdelay 0 -muxpreload 0 -f mpegts <output>`. No
/// `-avoid_negative_ts` (it would push the tail past the seam).
pub fn tail_segment_args(input: &str, output: &str, start: f64, duration: f64, offset: f64) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-y", "-ss"]);
    args.push(fmt_secs(start));
    args.extend(owned(&["-i", input, "-t"]));
    args.push(fmt_secs(duration));
    args.extend(owned(&["-c", "copy", "-map", "0", "-output_ts_offset"]));
    args.push(fmt_secs(offset));
    args.extend(owned(&SEGMENT_MUX));
    args.push(output.to_string());
    args
}

/// Joins the segments with the concat protocol and remuxes into the real
/// container: `-nostdin -y [rotation input flags] -i
/// concat:<seg1>|<seg2>... -c copy -map 0 [rotation output flags]
/// -avoid_negative_ts make_zero <output>`. Rotation flags only when
/// `rotation.degrees` is not 0 (a concatenated stream carries no display
/// matrix).
pub fn concat_args(segments: &[String], output: &str, rotation: Rotation) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-y"]);
    args.extend(restore_input_args(rotation));
    args.push("-i".to_string());
    args.push(format!("concat:{}", segments.join("|")));
    args.extend(owned(&["-c", "copy", "-map", "0"]));
    args.extend(restore_output_args(rotation));
    args.extend(owned(&["-avoid_negative_ts", "make_zero"]));
    args.push(output.to_string());
    args
}

/// A crop rectangle in source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The spatial crop: re-encodes the whole file, copies every other stream.
/// `-nostdin -y -i <input> -vf crop=<w>:<h>:<x>:<y> -c copy -c:v <encoder>
/// <encoder options> [-pix_fmt <pix_fmt>] -map 0 <output>`. No
/// `-noautorotate`: autorotation crops a phone clip in display orientation.
pub fn crop_args(input: &str, output: &str, rect: CropRect, encoder: Encoder, pix_fmt: Option<&str>) -> Vec<String> {
    let mut args = owned(&["-nostdin", "-y", "-i", input, "-vf"]);
    args.push(format!("crop={}:{}:{}:{}", rect.width, rect.height, rect.x, rect.y));
    args.extend(owned(&["-c", "copy", "-c:v", encoder.encoder]));
    args.extend(owned(encoder.options));
    if let Some(pix_fmt) = pix_fmt {
        args.extend(owned(&["-pix_fmt", pix_fmt]));
    }
    args.extend(owned(&["-map", "0"]));
    args.push(output.to_string());
    args
}

/// Frame times in seconds from `showinfo` stderr, ascending. Only lines that
/// contain `Parsed_showinfo` and a `pts_time:<number>` count (ffmpeg's own
/// progress lines carry times too); everything else, empty input included, is
/// ignored.
pub fn parse_keyframe_times(stderr: &str) -> Vec<f64> {
    let mut times: Vec<f64> = stderr
        .lines()
        .filter(|line| line.contains("Parsed_showinfo"))
        .filter_map(|line| {
            let after = line[line.find("pts_time:")? + "pts_time:".len()..].trim_start();
            let whole = digits_end(after.as_bytes(), 0);
            if whole == 0 {
                return None;
            }
            let end = if after.as_bytes().get(whole) == Some(&b'.') && after.as_bytes().get(whole + 1).is_some_and(u8::is_ascii_digit) {
                digits_end(after.as_bytes(), whole + 1)
            } else {
                whole
            };
            after[..end].parse::<f64>().ok().filter(|time| time.is_finite())
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times
}

/// Frames per second of the first video stream in a stream table: its `<n>
/// fps` field, else `<n> tbr`; `None` without a video stream. The NTSC rates
/// ffmpeg prints rounded map to their exact values: 23.98 -> 24000/1001,
/// 29.97 -> 30000/1001, 59.94 -> 60000/1001, 119.88 -> 120000/1001.
pub fn parse_video_frame_rate(stderr: &str) -> Option<f64> {
    let line = stderr.lines().find_map(|line| {
        line.match_indices("Video:")
            .find(|(index, _)| line[..*index].chars().next_back().is_none_or(|before| !(before.is_alphanumeric() || before == '_')))
            .map(|(index, _)| &line[index..])
    })?;
    let printed = number_before(line, " fps").or_else(|| number_before(line, " tbr"))?;
    let rate = match printed {
        "23.98" => 24000.0 / 1001.0,
        "29.97" => 30000.0 / 1001.0,
        "59.94" => 60000.0 / 1001.0,
        "119.88" => 120000.0 / 1001.0,
        other => other.parse::<f64>().ok()?,
    };
    (rate > 0.0).then_some(rate)
}

/// The first `[0-9]+(\.[0-9]+)?` in `text` that is directly followed by
/// `suffix`.
fn number_before<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let whole_end = digits_end(bytes, index);
        let end = if bytes.get(whole_end) == Some(&b'.') && bytes.get(whole_end + 1).is_some_and(u8::is_ascii_digit) {
            digits_end(bytes, whole_end + 1)
        } else {
            whole_end
        };
        if text[end..].starts_with(suffix) {
            return Some(&text[index..end]);
        }
        index = end;
    }
    None
}

/// The probe of `ffmpeg -version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegProbe {
    pub available: bool,
    pub version: Option<String>,
}

/// `ffmpeg -version`: the command a server probe runs.
pub fn probe_ffmpeg_command() -> &'static str {
    "ffmpeg -version"
}

/// `ffmpeg version 4.4.1-0ubuntu1 Copyright ...` gives available with version
/// `4.4.1-0ubuntu1`; anything else (`command not found`) is unavailable with
/// no version.
pub fn parse_ffmpeg_probe(stdout: &str) -> FfmpegProbe {
    let version = stdout
        .split_once("ffmpeg version ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .map(str::to_string);
    FfmpegProbe { available: version.is_some(), version }
}

/// Duration of the input in seconds out of a stream table (`  Duration:
/// 00:01:23.45, start: ...`); `None` for `Duration: N/A` or none printed.
pub fn parse_duration(stderr: &str) -> Option<f64> {
    let rest = stderr.split_once("Duration:")?.1.trim_start();
    clock_seconds(rest)
}

/// `hh:mm:ss(.fraction)` at the start of `text` as seconds; hours may pass 24.
fn clock_seconds(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let hours_end = digits_end(bytes, 0);
    if hours_end == 0 || bytes.get(hours_end) != Some(&b':') {
        return None;
    }
    let minutes_end = digits_end(bytes, hours_end + 1);
    if minutes_end == hours_end + 1 || bytes.get(minutes_end) != Some(&b':') {
        return None;
    }
    let seconds_end = digits_end(bytes, minutes_end + 1);
    if seconds_end == minutes_end + 1 {
        return None;
    }
    let end = if bytes.get(seconds_end) == Some(&b'.') && bytes.get(seconds_end + 1).is_some_and(u8::is_ascii_digit) {
        digits_end(bytes, seconds_end + 1)
    } else {
        seconds_end
    };
    let hours: f64 = text[..hours_end].parse().ok()?;
    let minutes: f64 = text[hours_end + 1..minutes_end].parse().ok()?;
    let seconds: f64 = text[minutes_end + 1..end].parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// The seconds of media ffmpeg has processed, from the LAST `time=` of its
/// progress output: `time=00:00:12.34` (fractions optional, hours past 24
/// fine). ffmpeg ends each progress line with `\r`, so a chunk may hold
/// several. A negative time (`time=-00:00:00.03`), `time=N/A` or no `time=`
/// is `None`.
pub fn parse_progress_seconds(chunk: &str) -> Option<f64> {
    let (_, after) = chunk.rsplit_once("time=")?;
    clock_seconds(after)
}

/// What an ffmpeg failure shows the user: stderr trimmed, split on `\n`, the
/// last three lines joined with a single space, cut to 400 characters. Empty
/// stderr gives an empty string.
pub fn stderr_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.trim().split('\n').collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    tail.chars().take(400).collect()
}
