//! Acceptance tests for the "format not playable" verdict. WebView2 lacks
//! codecs Electron's Chromium carried, and a player that cannot decode a
//! source shows black. The backend reads the file's stream table (the stderr
//! of `ffmpeg -i`) and says which codecs are in it; the renderer turns the
//! verdict, plus the player's own error, into a message.

use serde_json::json;
use winraid_lib::media::playability::{classify_stream_table, playability_reply, Playability};

fn table(video: &str, audio: Option<&str>) -> String {
    let mut text = format!(
        "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from '/v/a.mp4':\n  Duration: 00:00:10.00, start: 0.000000, bitrate: 1000 kb/s\n  Stream #0:0[0x1](und): Video: {video}, yuv420p(tv), 1920x1080, 30 fps"
    );
    if let Some(audio) = audio {
        text.push_str(&format!("\n  Stream #0:1[0x2](und): Audio: {audio}, 48000 Hz, stereo, fltp, 128 kb/s"));
    }
    text
}

#[test]
fn the_codecs_a_webview_plays_are_playable() {
    for video in ["h264 (High) (avc1 / 0x31637661)", "vp8", "vp9 (Profile 0)", "av1 (Main) (av01 / 0x31307661)"] {
        assert_eq!(classify_stream_table(&table(video, Some("aac (LC) (mp4a / 0x6134706D)"))), Playability::Playable, "{video}");
    }
}

#[test]
fn a_video_with_no_audio_is_playable() {
    assert_eq!(classify_stream_table(&table("h264 (High)", None)), Playability::Playable);
}

#[test]
fn every_audio_codec_the_webview_decodes_keeps_the_video_playable() {
    for audio in ["aac (LC)", "mp3 (mp3float)", "opus", "vorbis", "flac", "pcm_s16le ([1][0][0][0] / 0x0001)", "pcm_s24le", "PCM_S16LE"] {
        assert_eq!(classify_stream_table(&table("h264 (High)", Some(audio))), Playability::Playable, "{audio}");
    }
}

#[test]
fn hevc_is_risky_not_condemned() {
    let verdict = classify_stream_table(&table("hevc (Main 10) (hvc1 / 0x31637668)", Some("aac (LC)")));
    assert_eq!(verdict, Playability::Risky { video_codec: "hevc".into() });
}

#[test]
fn the_codecs_a_webview_never_plays_are_unplayable() {
    for codec in ["prores (apcn / 0x6E637061)", "wmv3 (Main)", "mpeg2video (Main)", "mpeg4 (Simple Profile)", "msmpeg4v3", "vc1", "h263", "dnxhd", "cinepak", "theora"] {
        let verdict = classify_stream_table(&table(codec, Some("aac (LC)")));
        let name = codec.split(' ').next().unwrap();
        assert_eq!(verdict, Playability::Unplayable { video_codec: name.into() }, "{codec}");
    }
}

#[test]
fn an_unplayable_video_is_reported_before_its_audio() {
    let verdict = classify_stream_table(&table("prores (apcn)", Some("ac3")));
    assert_eq!(verdict, Playability::Unplayable { video_codec: "prores".into() });
}

#[test]
fn a_playable_video_with_audio_the_webview_lacks_is_silent() {
    for audio in ["ac3 ([0] [0][0] / 0x2000)", "eac3", "dts (DTS-HD MA)", "truehd", "wmav2", "alac", "mp2"] {
        let verdict = classify_stream_table(&table("h264 (High)", Some(audio)));
        let name = audio.split(' ').next().unwrap();
        assert_eq!(verdict, Playability::SilentVideo { audio_codec: name.into() }, "{audio}");
    }
}

#[test]
fn the_first_audio_stream_decides() {
    let text = format!("{}\n  Stream #0:2[0x3](eng): Audio: ac3, 48000 Hz, 5.1(side), fltp, 384 kb/s", table("h264 (High)", Some("aac (LC)")));
    assert_eq!(classify_stream_table(&text), Playability::Playable);
}

#[test]
fn codec_names_compare_in_lowercase() {
    assert_eq!(classify_stream_table(&table("H264 (High)", Some("AAC (LC)"))), Playability::Playable);
    assert_eq!(classify_stream_table(&table("HEVC (Main)", None)), Playability::Risky { video_codec: "hevc".into() });
}

#[test]
fn attached_cover_art_is_not_the_video() {
    let text = "  Stream #0:0: Audio: mp3, 44100 Hz, stereo, fltp, 192 kb/s\n  Stream #0:1: Video: mjpeg (Baseline), yuvj420p(pc, bt470bg/unknown/unknown), 500x500 (attached pic)";
    assert_eq!(classify_stream_table(text), Playability::Unknown);
}

#[test]
fn cover_art_before_the_real_video_is_skipped() {
    let text = format!(
        "  Stream #0:0: Video: png, rgb24(pc), 64x64 (attached pic)\n{}",
        table("h264 (High)", Some("aac (LC)")).lines().skip(2).collect::<Vec<_>>().join("\n")
    );
    assert_eq!(classify_stream_table(&text), Playability::Playable);
}

#[test]
fn a_table_with_no_video_says_nothing() {
    assert_eq!(classify_stream_table("  Stream #0:0: Audio: flac, 44100 Hz, stereo"), Playability::Unknown);
    assert_eq!(classify_stream_table(""), Playability::Unknown);
    assert_eq!(classify_stream_table("/v/a.mp4: No such file or directory"), Playability::Unknown);
}

#[test]
fn the_reply_carries_a_status_and_the_codec_that_decided_it() {
    assert_eq!(playability_reply(&Playability::Playable), json!({ "ok": true, "status": "playable", "codec": null }));
    assert_eq!(
        playability_reply(&Playability::Unplayable { video_codec: "prores".into() }),
        json!({ "ok": true, "status": "unplayable", "codec": "prores" })
    );
    assert_eq!(
        playability_reply(&Playability::Risky { video_codec: "hevc".into() }),
        json!({ "ok": true, "status": "risky", "codec": "hevc" })
    );
    assert_eq!(
        playability_reply(&Playability::SilentVideo { audio_codec: "ac3".into() }),
        json!({ "ok": true, "status": "silent", "codec": "ac3" })
    );
    assert_eq!(playability_reply(&Playability::Unknown), json!({ "ok": true, "status": "unknown", "codec": null }));
}
