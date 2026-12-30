//! Acceptance tests for the ffmpeg argument builders and output parsers,
//! mirroring `electron/video-trim.test.js`, `video-rotate.test.js` and
//! `video-crop.test.js`. Every expected argument list below is the one those
//! suites assert (or the JS function computes for the same inputs), so the
//! Rust build cuts exactly where the Electron build did.

mod media_support;

use media_support::strs;
use winraid_lib::media::ffmpeg::*;

const NO_ROTATION_JOB: Rotation = NO_ROTATION;

fn h264() -> Encoder {
    encoder_for_codec(Some("h264")).unwrap()
}

// ---------------------------------------------------------------------------
// fmt_secs
// ---------------------------------------------------------------------------

#[test]
fn seconds_have_three_decimals() {
    assert_eq!(fmt_secs(1.5), "1.500");
    assert_eq!(fmt_secs(0.0), "0.000");
    assert_eq!(fmt_secs(7.1), "7.100");
    assert_eq!(fmt_secs(12.25), "12.250");
    assert_eq!(fmt_secs(3600.0), "3600.000");
}

#[test]
fn seconds_round_down_never_up_past_the_frame() {
    // 2 / 29.97 = 0.066733: the nearest millisecond (0.067) would skip it.
    assert_eq!(fmt_secs(0.066733), "0.066");
    assert_eq!(fmt_secs(0.0669999), "0.066");
    assert_eq!(fmt_secs(0.0001), "0.000");
}

#[test]
fn the_micro_offset_absorbs_float_noise() {
    assert_eq!(fmt_secs(2.0999999999999996), "2.100");
    assert_eq!(fmt_secs(10.0 - 0.002), "9.998");
    assert_eq!(fmt_secs(0.1 + 0.2), "0.300");
}

// ---------------------------------------------------------------------------
// shell_from_args
// ---------------------------------------------------------------------------

#[test]
fn plain_flags_stay_bare_and_everything_else_is_quoted() {
    assert_eq!(shell_from_args(&strs(&["-ss", "1.500", "-i", "/v/a b.mp4"])).unwrap(), "ffmpeg -ss 1.500 -i '/v/a b.mp4'");
}

#[test]
fn a_trim_renders_as_the_exec_line_the_electron_build_sent() {
    let args = trim_args("/mnt/user/v/a b.mp4", "/mnt/user/v/a b_trimmed.mp4", 1.5, 8.5);
    assert_eq!(
        shell_from_args(&args).unwrap(),
        "ffmpeg -nostdin -y -ss 1.500 -i '/mnt/user/v/a b.mp4' -t 8.500 -c copy -map 0 -avoid_negative_ts make_zero '/mnt/user/v/a b_trimmed.mp4'"
    );
}

#[test]
fn the_concat_input_is_not_a_plain_token_and_gets_quoted() {
    assert_eq!(shell_from_args(&strs(&["-i", "concat:/v/a.ts|/v/b.ts"])).unwrap(), "ffmpeg -i 'concat:/v/a.ts|/v/b.ts'");
}

#[test]
fn an_embedded_quote_is_escaped() {
    assert_eq!(shell_from_args(&strs(&["-i", "/v/it's.mp4"])).unwrap(), "ffmpeg -i '/v/it'\\''s.mp4'");
}

#[test]
fn a_control_character_in_an_argument_is_refused() {
    assert!(shell_from_args(&strs(&["-i", "/v/a\nb.mp4"])).is_err());
}

// ---------------------------------------------------------------------------
// Trim
// ---------------------------------------------------------------------------

#[test]
fn the_local_trim_argv_mirrors_the_remote_flags_unquoted() {
    assert_eq!(
        trim_args("C:\\tmp dir\\in.mp4", "C:\\tmp dir\\out.mp4", 1.5, 8.5),
        strs(&[
            "-nostdin", "-y", "-ss", "1.500", "-i", "C:\\tmp dir\\in.mp4", "-t", "8.500", "-c", "copy", "-map", "0",
            "-avoid_negative_ts", "make_zero", "C:\\tmp dir\\out.mp4",
        ])
    );
}

#[test]
fn the_audio_trim_copies_every_stream_so_cover_art_survives() {
    assert_eq!(
        audio_trim_args("/m/song.mp3", "/m/out.mp3", 3.0, 4.5, &[]),
        strs(&[
            "-nostdin", "-y", "-ss", "3.000", "-i", "/m/song.mp3", "-t", "4.500", "-c", "copy", "-map", "0",
            "-avoid_negative_ts", "make_zero", "/m/out.mp3",
        ])
    );
}

#[test]
fn the_audio_trim_re_encodes_only_the_audio() {
    let args = audio_trim_args("/m/s.flac", "/m/o.flac", 3.0, 4.5, &strs(&["-c:a", "flac"]));
    assert!(args.join(" ").contains("-c copy -c:a flac -map 0"));
}

#[test]
fn lossless_audio_codecs_re_encode_to_themselves() {
    assert_eq!(audio_codec_args(Some("flac")), strs(&["-c:a", "flac"]));
    assert_eq!(audio_codec_args(Some("pcm_s24le")), strs(&["-c:a", "pcm_s24le"]));
}

#[test]
fn vorbis_is_re_encoded_at_high_quality() {
    assert_eq!(audio_codec_args(Some("vorbis")), strs(&["-c:a", "libvorbis", "-q:a", "6"]));
}

#[test]
fn the_codecs_that_cut_cleanly_are_stream_copied() {
    for codec in [Some("mp3"), Some("aac"), Some("opus"), None] {
        assert!(audio_codec_args(codec).is_empty(), "{codec:?}");
    }
}

#[test]
fn the_audio_codec_ignores_attached_cover_art() {
    let stderr = "  Stream #0:0: Audio: mp3 (mp3float), 48000 Hz, mono, fltp, 128 kb/s\n  Stream #0:1: Video: png, rgb24(pc), 64x64 (attached pic)";
    assert_eq!(parse_audio_codec(stderr).as_deref(), Some("mp3"));
}

#[test]
fn no_audio_stream_has_no_audio_codec() {
    assert_eq!(parse_audio_codec("Stream #0:0: Video: h264, yuv420p, 640x360"), None);
}

#[test]
fn the_keyframe_probe_asks_only_for_keyframes_in_an_absolute_window() {
    assert_eq!(
        keyframe_probe_args("/v/in.mp4", 7.1, 12.0),
        strs(&[
            "-nostdin", "-hide_banner", "-skip_frame", "nokey", "-ss", "7.100", "-i", "/v/in.mp4", "-copyts", "-to", "19.100",
            "-an", "-sn", "-vf", "showinfo", "-f", "null", "-",
        ])
    );
}

#[test]
fn the_frame_probe_reads_half_a_second_either_side_of_the_cut() {
    assert_eq!(
        frame_probe_args("/v/in.mp4", 7.1),
        strs(&[
            "-nostdin", "-hide_banner", "-ss", "6.600", "-i", "/v/in.mp4", "-copyts", "-to", "7.600", "-an", "-sn", "-vf",
            "showinfo", "-f", "null", "-",
        ])
    );
}

#[test]
fn the_frame_probe_never_seeks_before_the_start_of_the_file() {
    assert_eq!(frame_probe_args("/v/in.mp4", 0.2)[3], "0.000");
}

#[test]
fn the_stream_probe_keeps_the_banner_that_carries_the_version() {
    assert_eq!(stream_probe_args("/v/in.mp4"), strs(&["-nostdin", "-i", "/v/in.mp4"]));
}

#[test]
fn showinfo_times_are_read_in_order() {
    let showinfo = [
        "frame=    2 fps=0.0 q=-0.0 size=N/A time=00:00:15.00 bitrate=N/A speed= 566x",
        "[Parsed_showinfo_0 @ 0x765ee4003380] n:   0 pts: 153600 pts_time:10      duration:    512 duration_time:0.0333333 fmt:yuv420p sar:1/1 s:640x360 i:P iskey:1 type:I checksum:36504054",
        "[Parsed_showinfo_0 @ 0x765ee4003380] n:   1 pts: 230400 pts_time:15.5    duration:    512 duration_time:0.0333333 fmt:yuv420p sar:1/1 s:640x360 i:P iskey:1 type:I checksum:F056B061",
    ]
    .join("\n");
    assert_eq!(parse_keyframe_times(&showinfo), vec![10.0, 15.5]);
}

#[test]
fn showinfo_times_are_sorted() {
    let showinfo = "[Parsed_showinfo_0 @ 0x1] pts_time:12.5 x\n[Parsed_showinfo_0 @ 0x1] pts_time:3 x";
    assert_eq!(parse_keyframe_times(showinfo), vec![3.0, 12.5]);
}

#[test]
fn only_showinfo_lines_count_as_frame_times() {
    assert!(parse_keyframe_times("ffmpeg version 7.1\n  Duration: 00:00:20.02, start: 0.000000\n").is_empty());
    assert!(parse_keyframe_times("").is_empty());
    assert!(parse_keyframe_times("pts_time:10 on a line that is not showinfo").is_empty());
}

#[test]
fn the_video_stream_gives_codec_and_pixel_format() {
    let line = "  Stream #0:0[0x1](und): Video: h264 (avc1 / 0x31637661), yuv420p(progressive), 640x360 [SAR 1:1 DAR 16:9], 800 kb/s, 30 fps";
    assert_eq!(parse_video_stream_info(line), VideoStreamInfo { codec: Some("h264".into()), pix_fmt: Some("yuv420p".into()) });
}

#[test]
fn a_profile_in_the_codec_name_and_a_ten_bit_format_parse() {
    let line = "  Stream #0:1: Video: hevc (Main 10) (hvc1 / 0x31637668), yuv420p10le(tv, bt2020nc/bt2020/smpte2084), 3840x2160";
    assert_eq!(parse_video_stream_info(line), VideoStreamInfo { codec: Some("hevc".into()), pix_fmt: Some("yuv420p10le".into()) });
}

#[test]
fn no_video_stream_gives_nothing() {
    assert_eq!(
        parse_video_stream_info("  Stream #0:0: Audio: aac (LC), 48000 Hz, stereo"),
        VideoStreamInfo { codec: None, pix_fmt: None }
    );
}

#[test]
fn a_source_codec_maps_to_the_encoder_that_reproduces_it() {
    let hevc = encoder_for_codec(Some("hevc")).unwrap();
    assert_eq!(h264().encoder, "libx264");
    assert_eq!(h264().options, ["-crf", "18", "-preset", "veryfast", "-bf", "0"]);
    assert_eq!(hevc.encoder, "libx265");
    assert_eq!(hevc.options, ["-crf", "20", "-preset", "veryfast", "-bf", "0"]);
    assert_eq!(encoder_for_codec(Some("mpeg4")).unwrap().encoder, "mpeg4");
    assert_eq!(encoder_for_codec(Some("mpeg4")).unwrap().options, ["-q:v", "3"]);
    assert_eq!(encoder_for_codec(Some("mpeg2video")).unwrap().encoder, "mpeg2video");
    assert_eq!(encoder_for_codec(Some("mpeg2video")).unwrap().options, ["-q:v", "3"]);
}

#[test]
fn an_unknown_codec_has_no_encoder() {
    assert_eq!(encoder_for_codec(Some("prores")), None);
    assert_eq!(encoder_for_codec(Some("vp9")), None);
    assert_eq!(encoder_for_codec(None), None);
}

#[test]
fn the_re_encode_seeks_fast_on_input_and_cuts_exactly_on_output() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/out.mp4",
        start: 7.1,
        end: 10.0,
        encoder: h264(),
        pix_fmt: Some("yuv420p"),
        rotation: NO_ROTATION_JOB,
        segment: false,
    };
    assert_eq!(
        reencode_args(&job),
        strs(&[
            "-nostdin", "-y", "-noautorotate", "-ss", "7.100", "-copyts", "-i", "/v/in.mp4", "-ss", "7.100", "-to", "10.000", "-c",
            "copy", "-c:v", "libx264", "-crf", "18", "-preset", "veryfast", "-bf", "0", "-pix_fmt", "yuv420p", "-map", "0",
            "-avoid_negative_ts", "make_zero", "/v/out.mp4",
        ])
    );
}

#[test]
fn the_re_encode_omits_the_pixel_format_when_the_source_is_unknown() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/h.mp4",
        start: 0.0,
        end: 1.0,
        encoder: h264(),
        pix_fmt: None,
        rotation: NO_ROTATION_JOB,
        segment: false,
    };
    assert!(!reencode_args(&job).contains(&"-pix_fmt".to_string()));
}

#[test]
fn the_re_encode_writes_the_source_rotation_back_when_it_makes_the_final_file() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/out.mp4",
        start: 0.0,
        end: 1.0,
        encoder: h264(),
        pix_fmt: Some("yuv420p"),
        rotation: Rotation { degrees: 90, modern: true },
        segment: false,
    };
    let args = reencode_args(&job);
    assert!(args.join(" ").contains("-display_rotation 270"));
    // The input flag precedes -noautorotate and the input.
    let rotation_at = args.iter().position(|arg| arg == "-display_rotation").unwrap();
    let input_at = args.iter().position(|arg| arg == "-i").unwrap();
    assert!(rotation_at < input_at);
}

#[test]
fn the_legacy_rotation_tag_goes_on_the_output_side() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/out.mp4",
        start: 0.0,
        end: 1.0,
        encoder: h264(),
        pix_fmt: Some("yuv420p"),
        rotation: Rotation { degrees: 90, modern: false },
        segment: false,
    };
    let args = reencode_args(&job);
    let joined = args.join(" ");
    assert!(joined.contains("-map 0 -metadata:s:v:0 rotate=90 -avoid_negative_ts make_zero /v/out.mp4"), "{joined}");
}

#[test]
fn a_segment_carries_no_rotation_and_ends_as_mpeg_ts() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/head.ts",
        start: 0.0,
        end: 1.0,
        encoder: h264(),
        pix_fmt: Some("yuv420p"),
        rotation: Rotation { degrees: 90, modern: true },
        segment: true,
    };
    let args = reencode_args(&job);
    assert!(!args.contains(&"-display_rotation".to_string()));
    assert!(args.join(" ").ends_with("-avoid_negative_ts make_zero -muxdelay 0 -muxpreload 0 -f mpegts /v/head.ts"));
}

#[test]
fn the_re_encode_never_lets_ffmpeg_bake_a_display_matrix_into_the_pixels() {
    let job = ReencodeJob {
        input: "/v/in.mp4",
        output: "/v/out.mp4",
        start: 0.0,
        end: 1.0,
        encoder: h264(),
        pix_fmt: None,
        rotation: NO_ROTATION_JOB,
        segment: false,
    };
    assert!(reencode_args(&job).contains(&"-noautorotate".to_string()));
}

#[test]
fn the_tail_is_copied_from_the_keyframe_and_offset_to_where_the_head_ends() {
    let args = tail_segment_args("/v/in.mp4", "/v/tail.ts", 10.0, 2.1, 2.9);
    assert_eq!(
        args,
        strs(&[
            "-nostdin", "-y", "-ss", "10.000", "-i", "/v/in.mp4", "-t", "2.100", "-c", "copy", "-map", "0", "-output_ts_offset",
            "2.900", "-muxdelay", "0", "-muxpreload", "0", "-f", "mpegts", "/v/tail.ts",
        ])
    );
    assert!(!args.contains(&"-avoid_negative_ts".to_string()));
}

#[test]
fn the_segments_are_joined_with_the_concat_protocol() {
    assert_eq!(
        concat_args(&strs(&["/v/head.ts", "/v/tail.ts"]), "/v/out.mp4", NO_ROTATION),
        strs(&[
            "-nostdin", "-y", "-i", "concat:/v/head.ts|/v/tail.ts", "-c", "copy", "-map", "0", "-avoid_negative_ts", "make_zero",
            "/v/out.mp4",
        ])
    );
}

#[test]
fn the_concat_restores_the_rotation_the_transport_streams_dropped() {
    let modern = concat_args(&strs(&["/v/a.ts"]), "/v/o.mp4", Rotation { degrees: 90, modern: true });
    assert!(modern.join(" ").contains("-display_rotation 270 -i concat:/v/a.ts"));
    let legacy = concat_args(&strs(&["/v/a.ts"]), "/v/o.mp4", Rotation { degrees: 90, modern: false });
    assert!(legacy.join(" ").contains("-metadata:s:v:0 rotate=90"));
}

// ---------------------------------------------------------------------------
// Frame rate
// ---------------------------------------------------------------------------

#[test]
fn the_frame_rate_is_read_off_the_video_stream() {
    let stderr = "Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080, 9873 kb/s, 29.97 fps, 29.97 tbr, 30k tbn (default)";
    let rate = parse_video_frame_rate(stderr).unwrap();
    assert!((rate - 30000.0 / 1001.0).abs() < 1e-6);
}

#[test]
fn the_ntsc_rates_ffmpeg_prints_rounded_map_to_their_exact_values() {
    let rate = |text: &str| parse_video_frame_rate(text).unwrap();
    assert!((rate("Video: h264, yuv420p, 1920x1080, 23.98 fps, 23.98 tbr") - 24000.0 / 1001.0).abs() < 1e-6);
    assert!((rate("Video: h264, yuv420p, 1920x1080, 59.94 fps, 59.94 tbr") - 60000.0 / 1001.0).abs() < 1e-6);
    assert!((rate("Video: h264, yuv420p, 1920x1080, 119.88 fps, 119.88 tbr") - 120000.0 / 1001.0).abs() < 1e-6);
    assert_eq!(rate("Video: hevc, yuv420p, 1920x1080, 60 fps, 60 tbr"), 60.0);
}

#[test]
fn the_frame_rate_falls_back_to_tbr() {
    assert_eq!(parse_video_frame_rate("Video: vp9, yuv420p, 1280x720, 25 tbr, 1k tbn"), Some(25.0));
}

#[test]
fn no_video_stream_has_no_frame_rate() {
    assert_eq!(parse_video_frame_rate("Stream #0:1: Audio: aac, 48000 Hz, stereo"), None);
    assert_eq!(parse_video_frame_rate(""), None);
}

// ---------------------------------------------------------------------------
// Rotation (video-rotate.test.js)
// ---------------------------------------------------------------------------

#[test]
fn display_rotation_needs_ffmpeg_5_1() {
    assert!(!supports_display_rotation(Some("4.4.1-0ubuntu1")));
    assert!(!supports_display_rotation(Some("5.0.2")));
    assert!(supports_display_rotation(Some("5.1.3")));
    assert!(supports_display_rotation(Some("n6.0")));
    assert!(supports_display_rotation(Some("7.1-essentials_build-www.gyan.dev")));
}

#[test]
fn a_git_build_or_an_unreported_version_is_assumed_modern() {
    assert!(supports_display_rotation(Some("N-113007-gc2184b65d2")));
    assert!(supports_display_rotation(None));
}

#[test]
fn a_display_matrix_is_counter_clockwise_and_read_as_clockwise_degrees() {
    let out = [
        "  Stream #0:0[0x1](und): Video: h264 (High), yuv420p, 1920x1080, 30 fps",
        "    Side data:",
        "      displaymatrix: rotation of -90.00 degrees",
    ]
    .join("\n");
    assert_eq!(parse_rotation(&out), 90);
    assert_eq!(parse_rotation("displaymatrix: rotation of 90.00 degrees"), 270);
    assert_eq!(parse_rotation("displaymatrix: rotation of -180.00 degrees"), 180);
}

#[test]
fn the_spaced_label_newer_ffmpeg_prints_is_read_too() {
    // Captured verbatim from ffmpeg 8.1.2. Missing it reads as no rotation
    // and rotates from the wrong origin.
    let out = [
        "  Stream #0:0[0x1](und): Video: h264 (Main) (avc1 / 0x31637661), yuv420p(progressive), 720x1280, 102 kb/s, 30 fps",
        "    Side data:",
        "      Display Matrix: rotation of -90.00 degrees",
    ]
    .join("\n");
    assert_eq!(parse_rotation(&out), 90);
}

#[test]
fn the_legacy_rotate_tag_is_already_clockwise() {
    let out = ["    Metadata:", "      rotate          : 90", "      handler_name    : VideoHandler"].join("\n");
    assert_eq!(parse_rotation(&out), 90);
}

#[test]
fn the_display_matrix_wins_over_the_legacy_tag() {
    assert_eq!(parse_rotation("rotate : 180\n displaymatrix: rotation of -90.00 degrees"), 90);
}

#[test]
fn no_rotation_reads_as_zero() {
    assert_eq!(parse_rotation("  Stream #0:0: Video: h264, yuv420p, 1280x720"), 0);
    assert_eq!(parse_rotation(""), 0);
}

#[test]
fn rotations_add_modulo_a_full_turn() {
    assert_eq!(combine_rotation(0, 90), 90);
    assert_eq!(combine_rotation(90, 90), 180);
    assert_eq!(combine_rotation(270, 90), 0);
    assert_eq!(combine_rotation(180, 270), 90);
}

#[test]
fn the_rotation_probe_opens_the_file_without_transcoding() {
    assert_eq!(probe_rotation_command("/v/a b.mp4").unwrap(), "ffmpeg -nostdin -hide_banner -i '/v/a b.mp4'");
}

#[test]
fn the_rotation_probe_refuses_a_control_character() {
    assert!(probe_rotation_command("/v/a\nb.mp4").is_err());
}

#[test]
fn the_modern_rotation_rewrites_the_display_matrix_with_a_ccw_flag() {
    let command = rotate_command("/mnt/user/v/a b.mp4", "/mnt/user/v/a b_rotated.mp4", Rotation { degrees: 90, modern: true }).unwrap();
    assert_eq!(
        command,
        "ffmpeg -nostdin -y -display_rotation 270 -i '/mnt/user/v/a b.mp4' -c copy -map 0 '/mnt/user/v/a b_rotated.mp4'"
    );
}

#[test]
fn the_legacy_rotation_writes_the_rotate_tag() {
    let command = rotate_command("/v/in.mp4", "/v/out.mp4", Rotation { degrees: 90, modern: false }).unwrap();
    assert_eq!(command, "ffmpeg -nostdin -y -i '/v/in.mp4' -c copy -map 0 -metadata:s:v:0 rotate=90 '/v/out.mp4'");
}

#[test]
fn an_absolute_zero_clears_the_rotation() {
    let command = rotate_command("/v/i.mp4", "/v/o.mp4", Rotation { degrees: 0, modern: true }).unwrap();
    assert!(command.contains("-display_rotation 0"));
}

#[test]
fn degrees_outside_the_four_quarter_turns_are_refused() {
    assert!(rotate_command("/v/i.mp4", "/v/o.mp4", Rotation { degrees: 45, modern: true }).is_err());
    assert!(rotate_args("/v/i.mp4", "/v/o.mp4", Rotation { degrees: 45, modern: false }).is_err());
    assert!(rotation_input_args(Rotation { degrees: 360, modern: true }).is_err());
    assert!(rotation_output_args(Rotation { degrees: 91, modern: false }).is_err());
}

#[test]
fn a_path_with_a_control_character_is_refused_in_the_rotate_command() {
    assert!(rotate_command("/v/a\nb.mp4", "/v/o.mp4", Rotation { degrees: 90, modern: true }).is_err());
}

#[test]
fn the_local_rotate_argv_mirrors_the_modern_flags() {
    assert_eq!(
        rotate_args("C:\\tmp dir\\in.mp4", "C:\\tmp dir\\out.mp4", Rotation { degrees: 180, modern: true }).unwrap(),
        strs(&[
            "-nostdin", "-y", "-display_rotation", "180", "-i", "C:\\tmp dir\\in.mp4", "-c", "copy", "-map", "0",
            "C:\\tmp dir\\out.mp4",
        ])
    );
}

#[test]
fn the_local_rotate_argv_mirrors_the_legacy_flags() {
    assert_eq!(
        rotate_args("in.mp4", "out.mp4", Rotation { degrees: 270, modern: false }).unwrap(),
        strs(&["-nostdin", "-y", "-i", "in.mp4", "-c", "copy", "-map", "0", "-metadata:s:v:0", "rotate=270", "out.mp4"])
    );
}

#[test]
fn the_input_side_flag_is_the_counter_clockwise_complement() {
    let flag = |degrees| rotation_input_args(Rotation { degrees, modern: true }).unwrap();
    assert_eq!(flag(90), strs(&["-display_rotation", "270"]));
    assert_eq!(flag(180), strs(&["-display_rotation", "180"]));
    assert_eq!(flag(270), strs(&["-display_rotation", "90"]));
    assert_eq!(flag(0), strs(&["-display_rotation", "0"]));
    assert!(rotation_input_args(Rotation { degrees: 90, modern: false }).unwrap().is_empty());
    assert!(rotation_output_args(Rotation { degrees: 90, modern: true }).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Crop (video-crop.test.js)
// ---------------------------------------------------------------------------

#[test]
fn the_crop_re_encodes_with_the_filter_and_copies_the_other_streams() {
    let rect = CropRect { x: 100, y: 50, width: 1280, height: 720 };
    assert_eq!(
        crop_args("/v/in.mp4", "/v/out.mp4", rect, h264(), Some("yuv420p")),
        strs(&[
            "-nostdin", "-y", "-i", "/v/in.mp4", "-vf", "crop=1280:720:100:50", "-c", "copy", "-c:v", "libx264", "-crf", "18",
            "-preset", "veryfast", "-bf", "0", "-pix_fmt", "yuv420p", "-map", "0", "/v/out.mp4",
        ])
    );
}

#[test]
fn the_crop_omits_the_pixel_format_when_it_is_unknown() {
    let rect = CropRect { x: 0, y: 0, width: 640, height: 360 };
    assert!(!crop_args("/v/in.mp4", "/v/out.mp4", rect, h264(), None).contains(&"-pix_fmt".to_string()));
}

#[test]
fn the_crop_leaves_autorotation_on_so_a_phone_clip_is_cropped_as_displayed() {
    let rect = CropRect { x: 0, y: 0, width: 640, height: 360 };
    assert!(!crop_args("/v/in.mp4", "/v/out.mp4", rect, h264(), Some("yuv420p")).contains(&"-noautorotate".to_string()));
}

#[test]
fn the_fallback_encoder_is_h264() {
    assert_eq!(FALLBACK_ENCODER.encoder, "libx264");
    assert_eq!(FALLBACK_ENCODER.options, ["-crf", "18", "-preset", "veryfast", "-bf", "0"]);
}

// ---------------------------------------------------------------------------
// The ffmpeg download pin and the version probe
// ---------------------------------------------------------------------------

#[test]
fn the_download_candidates_are_https_zips_from_fixed_releases() {
    assert!(!FFMPEG_WIN64_CANDIDATES.is_empty());
    for candidate in FFMPEG_WIN64_CANDIDATES {
        let url = candidate.url;
        assert_eq!(candidate.sha256.len(), 64, "{url} carries a SHA-256 pin");
        assert!(candidate.sha256.chars().all(|character| character.is_ascii_hexdigit()), "{url}");
        assert!(url.starts_with("https://"), "{url}");
        assert!(url.ends_with(".zip"), "{url}");
        assert!(!url.contains("latest"), "{url}");
        assert!(!url.contains("release-essentials"), "{url}");
        assert!(url.contains(FFMPEG_PINNED_VERSION), "{url}");
    }
}

#[test]
fn the_project_mirror_is_tried_first() {
    assert!(FFMPEG_WIN64_CANDIDATES[0].url.contains("github.com/rraspo/winraid-deps"));
    assert_eq!(FFMPEG_PINNED_VERSION, "8.1.2");
}

#[test]
fn the_version_probe_is_ffmpeg_dash_version() {
    assert_eq!(probe_ffmpeg_command(), "ffmpeg -version");
}

#[test]
fn an_installed_ffmpeg_reports_its_version() {
    assert_eq!(
        parse_ffmpeg_probe("ffmpeg version 4.4.1-0ubuntu1 Copyright (c) ..."),
        FfmpegProbe { available: true, version: Some("4.4.1-0ubuntu1".to_string()) }
    );
}

#[test]
fn a_missing_ffmpeg_reports_unavailable() {
    assert_eq!(parse_ffmpeg_probe("bash: ffmpeg: command not found"), FfmpegProbe { available: false, version: None });
    assert_eq!(parse_ffmpeg_probe(""), FfmpegProbe { available: false, version: None });
}

// ---------------------------------------------------------------------------
// Progress and failure text
// ---------------------------------------------------------------------------

#[test]
fn the_duration_is_read_from_the_stream_table() {
    let near = |text: &str, expected: f64| (parse_duration(text).unwrap() - expected).abs() < 1e-9;
    assert!(near("  Duration: 00:01:23.45, start: 0.000000, bitrate: 1000 kb/s", 83.45));
    assert!(near("  Duration: 01:00:00.00, start: 0", 3600.0));
    assert!(near("  Duration: 00:00:20.02, start: 0.000000", 20.02));
}

#[test]
fn an_unknown_duration_is_none() {
    assert_eq!(parse_duration("  Duration: N/A, bitrate: N/A"), None);
    assert_eq!(parse_duration("no duration here"), None);
}

#[test]
fn progress_is_the_last_time_in_the_chunk() {
    let chunk = "frame=  100 fps=50 q=28.0 size=     256kB time=00:00:04.00 bitrate= 524.3kbits/s speed=2.1x    \rframe=  150 fps=50 q=28.0 size=     512kB time=00:00:06.50 bitrate= 645.1kbits/s speed=2.0x    \r";
    assert_eq!(parse_progress_seconds(chunk), Some(6.5));
}

#[test]
fn progress_reads_hours_minutes_and_seconds() {
    assert_eq!(parse_progress_seconds("size=1kB time=01:02:03.50 bitrate=1kbits/s"), Some(3723.5));
    assert_eq!(parse_progress_seconds("time=00:00:12"), Some(12.0));
    assert_eq!(parse_progress_seconds("time=25:00:00.00"), Some(90000.0));
}

#[test]
fn a_negative_or_unknown_time_is_not_progress() {
    assert_eq!(parse_progress_seconds("time=-00:00:00.03 bitrate=N/A"), None);
    assert_eq!(parse_progress_seconds("size=N/A time=N/A bitrate=N/A"), None);
    assert_eq!(parse_progress_seconds("Input #0, mov,mp4, from 'in.mp4':"), None);
    assert_eq!(parse_progress_seconds(""), None);
}

#[test]
fn the_failure_message_is_the_last_three_lines_cut_to_400_characters() {
    assert_eq!(stderr_tail("a\nb\nc\nd\ne"), "c d e");
    assert_eq!(stderr_tail("lots of progress\nConversion failed!"), "lots of progress Conversion failed!");
    assert_eq!(stderr_tail("  \nNo space left on device\n  "), "No space left on device");
    assert_eq!(stderr_tail(""), "");
    let long = "x".repeat(1000);
    assert_eq!(stderr_tail(&long).len(), 400);
}
