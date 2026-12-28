//! Telling the user a video cannot be played, instead of a black player.
//!
//! WebView2 plays what Windows' media stack and Chromium's own decoders
//! cover; Electron's Chromium carried codecs the system webview does not
//! (HEVC needs a Windows extension, AC-3 and DTS audio are absent, ProRes,
//! WMV and MPEG-2 never play). The backend cannot ask the webview, but it can
//! read the file's stream table with ffmpeg and say which codecs are in it.
//! `remote:media-playability` returns that verdict; the renderer combines it
//! with the player's own failure (`MediaError.code` 4, source not supported)
//! so a file the table did not condemn but the player refused is reported the
//! same way.

use serde_json::{json, Value};

/// What the stream table says about playing the file in the webview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playability {
    /// Every codec is one the webview plays.
    Playable,
    /// The video codec is one the webview never plays: ProRes, WMV, MPEG-2,
    /// MPEG-4 part 2, MSMPEG-4, VC-1, H.263, DNxHD, Cinepak, and similar.
    Unplayable { video_codec: String },
    /// The video codec plays only on some PCs (HEVC, with the Windows HEVC
    /// extension): the player's own error decides.
    Risky { video_codec: String },
    /// The video plays but an audio codec the webview lacks (AC-3, E-AC-3,
    /// DTS, TrueHD, WMA, ALAC...) leaves it silent.
    SilentVideo { audio_codec: String },
    /// No video stream was found in the table (a probe that failed, or
    /// audio): nothing to say.
    Unknown,
}

/// Classifies a stream table (the stderr of `ffmpeg -i`). The first video
/// stream decides: h264, vp8, vp9 and av1 are playable, hevc is risky, any
/// other codec is unplayable (an attached cover-art stream such as mjpeg or
/// png flagged `(attached pic)` is not a video stream). Given a playable
/// video, the first audio stream: aac, mp3, opus, vorbis, flac and `pcm_*`
/// play; any other codec makes it `SilentVideo`; no audio stream is
/// `Playable`. Codec names compare lowercase.
pub fn classify_stream_table(stderr: &str) -> Playability {
    let video_codec = stderr
        .lines()
        .filter(|line| !line.contains("(attached pic)"))
        .find_map(|line| stream_codec(line, "Video:"));
    let Some(video_codec) = video_codec else { return Playability::Unknown };
    match video_codec.as_str() {
        "h264" | "vp8" | "vp9" | "av1" => {}
        "hevc" => return Playability::Risky { video_codec },
        _ => return Playability::Unplayable { video_codec },
    }
    match stderr.lines().find_map(|line| stream_codec(line, "Audio:")) {
        Some(audio_codec)
            if !matches!(audio_codec.as_str(), "aac" | "mp3" | "opus" | "vorbis" | "flac") && !audio_codec.starts_with("pcm_") =>
        {
            Playability::SilentVideo { audio_codec }
        }
        _ => Playability::Playable,
    }
}

/// The lowercase codec name that follows `label` on a `Stream` line.
fn stream_codec(line: &str, label: &str) -> Option<String> {
    let (before, after) = line.split_once(label)?;
    if !before.trim_end().ends_with(':') {
        return None;
    }
    let codec: String = after
        .trim_start()
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect();
    (!codec.is_empty()).then(|| codec.to_ascii_lowercase())
}

/// The renderer's reply to `remote:media-playability`: `{ "ok": true,
/// "status": "playable" | "unplayable" | "risky" | "silent" | "unknown",
/// "codec": "<codec or null>" }`; `codec` is the video codec for
/// `unplayable` and `risky`, the audio codec for `silent`, `null` otherwise.
pub fn playability_reply(playability: &Playability) -> Value {
    let (status, codec) = match playability {
        Playability::Playable => ("playable", None),
        Playability::Unplayable { video_codec } => ("unplayable", Some(video_codec)),
        Playability::Risky { video_codec } => ("risky", Some(video_codec)),
        Playability::SilentVideo { audio_codec } => ("silent", Some(audio_codec)),
        Playability::Unknown => ("unknown", None),
    };
    json!({ "ok": true, "status": status, "codec": codec })
}
