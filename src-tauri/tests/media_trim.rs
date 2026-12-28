//! Acceptance tests for the trim and crop routines, mirroring the `runTrim`,
//! `runAudioTrim`, `planTrim`, `snapCutToFrames` and `runCrop` suites in
//! `electron/video-trim.test.js` and `video-crop.test.js`, run against a
//! scripted ffmpeg host. Added on top of the JS suites: cancel, progress,
//! and a cancel that must never be mistaken for "a probe failed, degrade".

mod media_support;

use std::ops::ControlFlow;
use std::sync::Mutex;

use media_support::*;
use serde_json::json;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::media::crop::{parse_crop_rect, run_crop};
use winraid_lib::media::ffmpeg::{
    audio_trim_args, encoder_for_codec, stream_probe_args, CropRect,
};
use winraid_lib::media::ffmpeg_host::{FfmpegRun, RunnerError};
use winraid_lib::media::trim::{
    is_audio_path, plan_trim, run_trim, sibling_path, snap_cut_to_frames, EditFailure, TrimJob, TrimMode, TrimOutcome,
    TrimPlan, KEYFRAME_TOLERANCE, KEYFRAME_WINDOW,
};

const SHOWINFO: &str = "[Parsed_showinfo_0 @ 0x1] n: 0 pts: 153600 pts_time:10 iskey:1 type:I";
const STREAMS: &str =
    "ffmpeg version 7.1 Copyright (c) 2000-2024\n  Stream #0:0: Video: h264 (avc1 / 0x31637661), yuv420p(progressive), 640x360";

/// What the fake ffmpeg answers, as `makeExec` does in the JS suite.
#[derive(Clone, Copy)]
struct Script {
    showinfo: &'static str,
    streams: &'static str,
    /// stderr of a frame probe, from its arguments.
    frames: fn(&[String]) -> String,
    /// A message makes that run exit 1 with it.
    fail_on: fn(&[String]) -> Option<&'static str>,
    /// True makes that run unable to start at all.
    cannot_start: fn(&[String]) -> bool,
}

fn no_frames(_: &[String]) -> String {
    String::new()
}

fn never_fails(_: &[String]) -> Option<&'static str> {
    None
}

fn never_blocked(_: &[String]) -> bool {
    false
}

const SCRIPT: Script = Script {
    showinfo: SHOWINFO,
    streams: STREAMS,
    frames: no_frames,
    fail_on: never_fails,
    cannot_start: never_blocked,
};

impl Script {
    fn host(self) -> ScriptedHost {
        ScriptedHost::new(move |args| {
            if (self.cannot_start)(args) {
                return run_cannot_start("exec timed out");
            }
            if is_frame_probe(args) {
                return run_ok(&(self.frames)(args));
            }
            if is_keyframe_probe(args) {
                return run_ok(self.showinfo);
            }
            if is_stream_probe(args) {
                return run_probe(self.streams);
            }
            match (self.fail_on)(args) {
                Some(message) => run_failed(message),
                None => run_ok(""),
            }
        })
    }
}

struct Logs(Mutex<Vec<(LogLevel, String)>>);

impl Logs {
    fn new() -> Logs {
        Logs(Mutex::new(Vec::new()))
    }

    fn sink(&self) -> impl Fn(LogLevel, &str) + Send + Sync + '_ {
        move |level, message| self.0.lock().unwrap().push((level, message.to_string()))
    }

    fn has(&self, level: LogLevel, needle: &str) -> bool {
        self.0.lock().unwrap().iter().any(|(logged, message)| *logged == level && message.contains(needle))
    }
}

const JOB: TrimJob<'static> = TrimJob { input: "/v/in.mp4", output: "/v/.tmp-out.mp4", start: 7.1, end: 12.1 };

async fn trim(host: &ScriptedHost, job: TrimJob<'_>) -> Result<TrimOutcome, EditFailure> {
    let logs = Logs::new();
    let mut sink = |_fraction: f64| ControlFlow::Continue(());
    let result = run_trim(host, job, &logs.sink(), &mut sink).await;
    result
}

fn outcome(mode: TrimMode, degraded: bool) -> Result<TrimOutcome, EditFailure> {
    Ok(TrimOutcome { mode, degraded })
}

// ---------------------------------------------------------------------------
// planTrim
// ---------------------------------------------------------------------------

#[test]
fn the_keyframe_tolerance_is_under_half_a_frame_at_sixty_fps() {
    assert_eq!(KEYFRAME_TOLERANCE, 0.01);
    assert_eq!(KEYFRAME_WINDOW, 30.0);
}

#[test]
fn a_cut_on_a_keyframe_is_a_stream_copy() {
    let encoder = encoder_for_codec(Some("h264"));
    assert_eq!(plan_trim(10.0, 20.0, &[10.0, 15.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Copy { at: Some(10.0) });
}

#[test]
fn sub_frame_float_drift_still_counts_as_on_the_keyframe() {
    let encoder = encoder_for_codec(Some("h264"));
    assert_eq!(plan_trim(10.004, 20.0, &[10.0, 15.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Copy { at: Some(10.0) });
    assert_eq!(plan_trim(9.996, 20.0, &[10.0, 15.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Copy { at: Some(10.0) });
}

#[test]
fn a_cut_between_keyframes_splits_at_the_next_one() {
    let encoder = encoder_for_codec(Some("h264"));
    assert_eq!(plan_trim(7.1, 12.1, &[10.0, 15.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Smart { split_at: 10.0 });
}

#[test]
fn a_selection_without_a_keyframe_is_re_encoded_whole() {
    let encoder = encoder_for_codec(Some("h264"));
    assert_eq!(plan_trim(7.1, 9.0, &[10.0, 15.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Reencode);
    assert_eq!(plan_trim(7.1, 12.1, &[], encoder, KEYFRAME_TOLERANCE), TrimPlan::Reencode);
}

#[test]
fn a_keyframe_right_at_the_end_does_not_count_as_inside_the_selection() {
    let encoder = encoder_for_codec(Some("h264"));
    assert_eq!(plan_trim(7.1, 10.005, &[10.0], encoder, KEYFRAME_TOLERANCE), TrimPlan::Reencode);
}

#[test]
fn without_an_encoder_for_the_codec_it_stays_a_plain_copy() {
    assert_eq!(plan_trim(7.1, 12.1, &[10.0], None, KEYFRAME_TOLERANCE), TrimPlan::Copy { at: None });
}

// ---------------------------------------------------------------------------
// Frame snapping
// ---------------------------------------------------------------------------

#[test]
fn the_cut_starts_on_the_frame_shown_at_the_start_and_ends_halfway_past_the_end_frame() {
    // ffmpeg keeps a frame that starts exactly on the end time, so the end
    // sits half a frame clear of both the Out frame and the one after it.
    let frames = [1.0, 1.0333, 1.0667, 1.1];
    let (start, end) = snap_cut_to_frames(1.05, 1.04, &frames, &frames);
    assert_eq!(start, 1.0333);
    assert!((end - 1.05).abs() < 1e-6, "{end}");
}

#[test]
fn a_time_no_probed_frame_brackets_is_kept() {
    assert_eq!(snap_cut_to_frames(0.5, 9.99, &[1.0, 2.0], &[9.0, 9.5]), (0.5, 9.99));
}

#[test]
fn an_end_on_the_last_probed_frame_has_no_next_frame_and_is_kept() {
    assert_eq!(snap_cut_to_frames(1.0, 9.5, &[1.0], &[9.0, 9.5]), (1.0, 9.5));
}

// ---------------------------------------------------------------------------
// Names and kinds
// ---------------------------------------------------------------------------

#[test]
fn a_sibling_goes_before_the_extension() {
    assert_eq!(sibling_path("/v/x.mp4", "-head", Some(".ts")), "/v/x-head.ts");
    assert_eq!(sibling_path("/v/x.mp4", "-tail", None), "/v/x-tail.mp4");
}

#[test]
fn a_hidden_temp_file_keeps_its_segments_beside_it_not_beside_its_folder() {
    assert_eq!(sibling_path("/v/.winraid-trim-1234", "-head", Some(".ts")), "/v/.winraid-trim-1234-head.ts");
}

#[test]
fn a_dot_in_a_folder_name_is_not_an_extension() {
    assert_eq!(sibling_path("/v.old/clip", "-head", Some(".ts")), "/v.old/clip-head.ts");
}

#[test]
fn a_windows_separator_counts_too() {
    assert_eq!(sibling_path("C:\\tmp dir\\out.mp4", "-head", Some(".ts")), "C:\\tmp dir\\out-head.ts");
}

#[test]
fn audio_is_recognised_by_extension_in_any_case() {
    for name in ["a.mp3", "a.flac", "a.wav", "a.aac", "a.ogg", "a.m4a", "a.opus", "/m/SONG.M4A"] {
        assert!(is_audio_path(name), "{name}");
    }
    for name in ["a.mp4", "a.mkv", "a.jpg", "mp3", "/m/a.mp3/readme"] {
        assert!(!is_audio_path(name), "{name}");
    }
}

// ---------------------------------------------------------------------------
// run_trim on video
// ---------------------------------------------------------------------------

#[tokio::test]
async fn it_cuts_the_head_copies_the_tail_and_concatenates_them() {
    let host = SCRIPT.host();
    let result = trim(&host, JOB).await;

    assert_eq!(result, outcome(TrimMode::Smart, false));
    let cuts = host.cuts();
    assert_eq!(cuts.len(), 3);
    let (head, tail, concat) = (&cuts[0], &cuts[1], &cuts[2]);
    assert!(head.contains(&"libx264".to_string()));
    assert!(head.contains(&"/v/.tmp-out-head.ts".to_string()));
    // The head stops short of the keyframe the tail starts on, or ffmpeg
    // writes that frame into both and it plays twice at the seam.
    assert!(joined(head).contains("-to 9.998"), "{}", joined(head));
    assert!(joined(tail).contains("-ss 10.000"));
    assert!(joined(tail).contains("-output_ts_offset 2.900"));
    assert!(concat.contains(&"concat:/v/.tmp-out-head.ts|/v/.tmp-out-tail.ts".to_string()));
    assert_eq!(concat.last().unwrap(), "/v/.tmp-out.mp4");
    assert_eq!(host.removed(), ["/v/.tmp-out-head.ts", "/v/.tmp-out-tail.ts"]);
}

#[tokio::test]
async fn the_probes_run_before_the_cuts_in_a_fixed_order() {
    let host = SCRIPT.host();
    trim(&host, JOB).await.unwrap();
    let calls = host.calls();
    assert!(is_frame_probe(&calls[0]) && is_frame_probe(&calls[1]));
    assert!(is_stream_probe(&calls[2]));
    assert!(is_keyframe_probe(&calls[3]));
    assert_eq!(calls.len(), 7);
}

#[tokio::test]
async fn the_keyframe_probe_looks_a_selection_or_thirty_seconds_ahead() {
    let host = SCRIPT.host();
    trim(&host, JOB).await.unwrap();
    // Window is min(end - start, 30) from the start: 5 s here.
    let probe = host.calls().into_iter().find(|args| is_keyframe_probe(args)).unwrap();
    assert_eq!(arg_after(&probe, "-ss"), "7.100");
    assert_eq!(arg_after(&probe, "-to"), "12.100");

    let long = SCRIPT.host();
    trim(&long, TrimJob { start: 0.0, end: 600.0, ..JOB }).await.unwrap();
    let probe = long.calls().into_iter().find(|args| is_keyframe_probe(args)).unwrap();
    assert_eq!(arg_after(&probe, "-to"), "30.000");
}

#[tokio::test]
async fn a_segment_name_stays_beside_an_extensionless_hidden_temp_file() {
    let host = SCRIPT.host();
    trim(&host, TrimJob { output: "/v/.winraid-trim-1234", ..JOB }).await.unwrap();
    let cuts = host.cuts();
    assert!(cuts[0].contains(&"/v/.winraid-trim-1234-head.ts".to_string()));
    assert!(cuts[1].contains(&"/v/.winraid-trim-1234-tail.ts".to_string()));
}

#[tokio::test]
async fn the_source_rotation_is_carried_through_to_the_joined_file() {
    let host = Script {
        streams: "ffmpeg version 7.1\n  Stream #0:0: Video: h264 (avc1), yuv420p, 640x360\n      displaymatrix: rotation of -90.00 degrees",
        ..SCRIPT
    }
    .host();
    trim(&host, JOB).await.unwrap();
    assert!(joined(&host.cuts()[2]).contains("-display_rotation 270"));
}

#[tokio::test]
async fn an_old_ffmpeg_gets_the_legacy_rotate_tag() {
    let host = Script {
        streams: "ffmpeg version 4.4.1\n  Stream #0:0: Video: h264 (avc1), yuv420p, 640x360\n      displaymatrix: rotation of -90.00 degrees",
        ..SCRIPT
    }
    .host();
    trim(&host, JOB).await.unwrap();
    assert!(joined(&host.cuts()[2]).contains("-metadata:s:v:0 rotate=90"));
}

#[tokio::test]
async fn a_cut_already_on_a_keyframe_is_one_stream_copy() {
    let host = Script { showinfo: "[Parsed_showinfo_0 @ 0x1] n: 0 pts_time:7.1 iskey:1", ..SCRIPT }.host();
    let result = trim(&host, JOB).await;

    assert_eq!(result, outcome(TrimMode::Copy, false));
    let cuts = host.cuts();
    assert_eq!(cuts.len(), 1);
    assert!(joined(&cuts[0]).contains("-c copy -map 0 -avoid_negative_ts make_zero"));
}

#[tokio::test]
async fn a_selection_with_no_keyframe_is_re_encoded_straight_into_the_container() {
    let host = Script { showinfo: "", ..SCRIPT }.host();
    let result = trim(&host, JOB).await;

    assert_eq!(result, outcome(TrimMode::Reencode, false));
    let cut = &host.cuts()[0];
    assert!(cut.contains(&"libx264".to_string()));
    assert!(!cut.contains(&"-f".to_string()), "no transport stream");
    assert_eq!(cut.last().unwrap(), "/v/.tmp-out.mp4");
}

#[tokio::test]
async fn a_codec_without_an_encoder_is_stream_copied() {
    let host = Script { streams: "  Stream #0:0: Video: prores (apcn), yuv422p10le, 1920x1080", ..SCRIPT }.host();
    let result = trim(&host, JOB).await;
    assert_eq!(result, outcome(TrimMode::Copy, false));
    assert!(joined(host.cuts().last().unwrap()).contains("-c copy"));
}

#[tokio::test]
async fn a_probe_that_blows_up_falls_back_to_a_stream_copy_and_says_why() {
    fn blocked(args: &[String]) -> bool {
        args.iter().any(|arg| arg == "showinfo")
    }
    let host = Script { cannot_start: blocked, ..SCRIPT }.host();
    let logs = Logs::new();
    let mut sink = |_fraction: f64| ControlFlow::Continue(());
    let result = run_trim(&host, JOB, &logs.sink(), &mut sink).await;

    assert_eq!(result, outcome(TrimMode::Copy, true));
    assert!(logs.has(LogLevel::Warn, "exec timed out"));
}

#[tokio::test]
async fn a_failing_head_re_encode_falls_back_to_a_stream_copy() {
    fn encoder_missing(args: &[String]) -> Option<&'static str> {
        args.iter().any(|arg| arg == "libx264").then_some("Unknown encoder libx264")
    }
    let host = Script { fail_on: encoder_missing, ..SCRIPT }.host();
    let logs = Logs::new();
    let mut sink = |_fraction: f64| ControlFlow::Continue(());
    let result = run_trim(&host, JOB, &logs.sink(), &mut sink).await;

    assert_eq!(result, outcome(TrimMode::Copy, true));
    assert!(logs.has(LogLevel::Warn, "Unknown encoder"));
    assert!(host.removed().contains(&"/v/.tmp-out-head.ts".to_string()));
}

#[tokio::test]
async fn a_stream_that_cannot_ride_a_transport_stream_falls_back_too() {
    fn no_mpegts(args: &[String]) -> Option<&'static str> {
        args.iter().any(|arg| arg == "mpegts").then_some("Subtitle codec 94213 not supported")
    }
    let host = Script { fail_on: no_mpegts, ..SCRIPT }.host();
    assert_eq!(trim(&host, JOB).await, outcome(TrimMode::Copy, true));
}

#[tokio::test]
async fn a_failing_concat_falls_back_to_a_stream_copy_and_cleans_up_the_segments() {
    fn concat_fails(args: &[String]) -> Option<&'static str> {
        args.iter().any(|arg| arg.starts_with("concat:")).then_some("Invalid data found when processing input")
    }
    let host = Script { fail_on: concat_fails, ..SCRIPT }.host();
    assert_eq!(trim(&host, JOB).await, outcome(TrimMode::Copy, true));
    assert_eq!(host.removed(), ["/v/.tmp-out-head.ts", "/v/.tmp-out-tail.ts"]);
}

#[tokio::test]
async fn a_failing_tail_falls_back_and_cleans_up_both_segments() {
    fn tail_fails(args: &[String]) -> Option<&'static str> {
        args.iter().any(|arg| arg == "-output_ts_offset").then_some("tail broke")
    }
    let host = Script { fail_on: tail_fails, ..SCRIPT }.host();
    assert_eq!(trim(&host, JOB).await, outcome(TrimMode::Copy, true));
    assert_eq!(host.removed(), ["/v/.tmp-out-head.ts", "/v/.tmp-out-tail.ts"]);
}

#[tokio::test]
async fn the_cut_snaps_to_the_frames_the_preview_showed() {
    // 30 fps around both cut points. 7.12 shows the frame at 7.1; 12.11 shows
    // the frame at 12.1, which is the last one kept.
    fn frames(args: &[String]) -> String {
        let from: f64 = arg_after(args, "-ss").parse().unwrap();
        if from < 9.0 {
            showinfo_frames(&[7.0667, 7.1, 7.1333, 7.1667])
        } else {
            showinfo_frames(&[12.0667, 12.1, 12.1333, 12.1667])
        }
    }
    let host = Script { frames, ..SCRIPT }.host();
    trim(&host, TrimJob { start: 7.12, end: 12.11, ..JOB }).await.unwrap();

    let cuts = host.cuts();
    assert!(joined(&cuts[0]).contains("-ss 7.100 -copyts"), "{}", joined(&cuts[0]));
    // Halfway between the Out frame (12.1) and the next (12.1333).
    assert!(joined(&cuts[1]).contains("-t 2.116"), "{}", joined(&cuts[1]));
    assert!(joined(&cuts[1]).contains("-output_ts_offset 2.900"));
}

#[tokio::test]
async fn the_requested_times_stand_when_the_frame_probe_finds_nothing_or_fails() {
    let host = Script { frames: no_frames, ..SCRIPT }.host();
    trim(&host, JOB).await.unwrap();
    assert!(joined(&host.cuts()[0]).contains("-ss 7.100 -copyts"));

    fn frame_probe_dies(args: &[String]) -> bool {
        args.iter().any(|arg| arg == "showinfo") && !args.iter().any(|arg| arg == "-skip_frame")
    }
    let failing = Script { cannot_start: frame_probe_dies, ..SCRIPT }.host();
    let logs = Logs::new();
    let mut sink = |_fraction: f64| ControlFlow::Continue(());
    let result = run_trim(&failing, JOB, &logs.sink(), &mut sink).await;
    assert_eq!(result, outcome(TrimMode::Smart, false));
    assert!(logs.has(LogLevel::Warn, "exec timed out"));
}

#[tokio::test]
async fn a_cut_time_is_never_rounded_up_past_the_frame_it_starts_on() {
    // 2 / 29.97 = 0.066733: rounding to the nearest millisecond (0.067) would
    // skip that frame, so cut times round down.
    fn frames(_: &[String]) -> String {
        showinfo_frames(&[0.033367, 0.066733, 0.1001])
    }
    let host = Script { showinfo: "", frames, ..SCRIPT }.host();
    trim(&host, TrimJob { start: 0.07, end: 0.5, ..JOB }).await.unwrap();
    assert!(joined(&host.cuts()[0]).contains("-ss 0.066 -copyts"));
}

#[tokio::test]
async fn a_keyframe_aligned_copy_seeks_just_past_the_keyframe() {
    let host = Script { showinfo: "[Parsed_showinfo_0 @ 0x1] n: 0 pts_time:10 iskey:1", ..SCRIPT }.host();
    let result = trim(&host, TrimJob { start: 10.0, end: 12.0, ..JOB }).await;
    assert_eq!(result, outcome(TrimMode::Copy, false));
    let copy = joined(&host.cuts()[0]);
    assert!(copy.contains("-ss 10.001 -i"), "{copy}");
    assert!(copy.contains("-t 2.000"), "{copy}");
}

#[tokio::test]
async fn a_failing_stream_copy_is_reported_not_hidden() {
    fn disk_full(_: &[String]) -> Option<&'static str> {
        Some("No space left on device")
    }
    let host = Script { showinfo: "[Parsed_showinfo_0 @ 0x1] pts_time:7.1 iskey:1", fail_on: disk_full, ..SCRIPT }.host();
    assert_eq!(trim(&host, JOB).await, Err(EditFailure::Failed("No space left on device".to_string())));
}

#[tokio::test]
async fn a_failure_with_no_message_names_the_exit_code() {
    let host = ScriptedHost::new(|args| {
        if is_stream_probe(args) {
            return run_probe(STREAMS);
        }
        if is_keyframe_probe(args) {
            return run_ok("[Parsed_showinfo_0 @ 0x1] pts_time:7.1 iskey:1");
        }
        if is_frame_probe(args) {
            return run_ok("");
        }
        Ok(FfmpegRun { code: 137, stderr: String::new() })
    });
    assert_eq!(trim(&host, JOB).await, Err(EditFailure::Failed("ffmpeg exited 137".to_string())));
}

#[tokio::test]
async fn a_degraded_copy_that_fails_too_is_the_reported_failure() {
    fn everything_fails(args: &[String]) -> Option<&'static str> {
        args.iter().any(|arg| arg == "-c").then_some("Permission denied")
    }
    let host = Script { fail_on: everything_fails, ..SCRIPT }.host();
    assert_eq!(trim(&host, JOB).await, Err(EditFailure::Failed("Permission denied".to_string())));
}

// ---------------------------------------------------------------------------
// run_trim on audio
// ---------------------------------------------------------------------------

fn audio_host(codec: &'static str, cut: Result<FfmpegRun, RunnerError>) -> ScriptedHost {
    let cut = Mutex::new(Some(cut));
    ScriptedHost::new(move |args| {
        if is_stream_probe(args) {
            return run_probe(&format!("  Stream #0:0: Audio: {codec}, 48000 Hz, stereo"));
        }
        cut.lock().unwrap().take().unwrap_or_else(|| run_ok(""))
    })
}

const AUDIO_JOB: TrimJob<'static> = TrimJob { input: "/m/song.mp3", output: "/m/.winraid-trim-1.mp3", start: 2.0, end: 9.5 };

#[tokio::test]
async fn audio_is_probed_once_and_cut_in_one_run_without_the_keyframe_probe() {
    let host = audio_host("mp3", run_ok(""));
    assert_eq!(trim(&host, AUDIO_JOB).await, outcome(TrimMode::Copy, false));
    assert_eq!(
        host.calls(),
        vec![
            stream_probe_args("/m/song.mp3"),
            audio_trim_args("/m/song.mp3", "/m/.winraid-trim-1.mp3", 2.0, 7.5, &[]),
        ]
    );
}

#[tokio::test]
async fn audio_is_recognised_whatever_the_extension_case() {
    let host = audio_host("aac", run_ok(""));
    trim(&host, TrimJob { input: "/m/SONG.M4A", ..AUDIO_JOB }).await.unwrap();
    assert_eq!(host.calls().len(), 2);
    assert!(!host.calls().iter().flatten().any(|arg| arg == "showinfo"));
}

#[tokio::test]
async fn vorbis_is_re_encoded_by_codec_not_by_extension() {
    let host = audio_host("vorbis", run_ok(""));
    let result = trim(&host, TrimJob { input: "/m/song.ogg", ..AUDIO_JOB }).await;
    assert_eq!(result, outcome(TrimMode::Reencode, false));
    assert!(joined(&host.calls()[1]).contains("-c:a libvorbis"));
}

#[tokio::test]
async fn an_ogg_holding_opus_is_stream_copied() {
    let host = audio_host("opus", run_ok(""));
    let result = trim(&host, TrimJob { input: "/m/song.ogg", ..AUDIO_JOB }).await;
    assert_eq!(result, outcome(TrimMode::Copy, false));
    assert!(!host.calls()[1].contains(&"-c:a".to_string()));
}

#[tokio::test]
async fn audio_is_still_cut_as_a_stream_copy_when_the_probe_itself_fails() {
    let host = ScriptedHost::new(|args| {
        if is_stream_probe(args) {
            return run_cannot_start("channel closed");
        }
        run_ok("")
    });
    let result = trim(&host, TrimJob { input: "/m/song.wav", ..AUDIO_JOB }).await;
    assert_eq!(result, outcome(TrimMode::Copy, true));
}

#[tokio::test]
async fn an_audio_cut_that_fails_reports_the_ffmpeg_error() {
    let host = audio_host("mp3", run_failed("Invalid data found when processing input"));
    assert_eq!(
        trim(&host, AUDIO_JOB).await,
        Err(EditFailure::Failed("Invalid data found when processing input".to_string()))
    );
}

// ---------------------------------------------------------------------------
// Cancel and progress
// ---------------------------------------------------------------------------

async fn trim_with_sink(
    host: &ScriptedHost,
    job: TrimJob<'_>,
    sink: &mut (dyn FnMut(f64) -> ControlFlow<()> + Send),
) -> Result<TrimOutcome, EditFailure> {
    let logs = Logs::new();
    let result = run_trim(host, job, &logs.sink(), sink).await;
    result
}

#[tokio::test]
async fn a_cancel_during_the_head_stops_everything_and_never_degrades() {
    let host = SCRIPT.host().with_progress(|_| vec![0.5]);
    let mut cancel_at_once = |_fraction: f64| ControlFlow::Break(());
    let result = trim_with_sink(&host, JOB, &mut cancel_at_once).await;

    assert_eq!(result, Err(EditFailure::Canceled));
    assert_eq!(host.canceled_runs(), 1);
    // The head started, nothing after it: no tail, no concat, no copy.
    assert_eq!(host.cuts().len(), 1);
    assert_eq!(host.removed(), ["/v/.tmp-out-head.ts", "/v/.tmp-out-tail.ts"]);
}

#[tokio::test]
async fn a_cancel_during_a_plain_copy_is_a_cancel() {
    let host = Script { showinfo: "[Parsed_showinfo_0 @ 0x1] pts_time:7.1 iskey:1", ..SCRIPT }.host().with_progress(|_| vec![1.0]);
    let mut cancel_at_once = |_fraction: f64| ControlFlow::Break(());
    assert_eq!(trim_with_sink(&host, JOB, &mut cancel_at_once).await, Err(EditFailure::Canceled));
    assert_eq!(host.cuts().len(), 1);
}

#[tokio::test]
async fn a_host_reporting_a_cancel_is_a_cancel_even_from_a_probe() {
    let host = ScriptedHost::new(|args| {
        if is_stream_probe(args) {
            return Err(RunnerError::Canceled);
        }
        run_ok("")
    });
    assert_eq!(trim(&host, JOB).await, Err(EditFailure::Canceled));
}

#[tokio::test]
async fn progress_of_a_single_copy_is_the_seconds_over_the_run_length() {
    let mut fractions = Vec::new();
    let host = Script { showinfo: "[Parsed_showinfo_0 @ 0x1] pts_time:7.1 iskey:1", ..SCRIPT }.host().with_progress(|_| vec![1.0, 2.5, 5.0]);
    {
        let mut sink = collect_fractions(&mut fractions);
        trim_with_sink(&host, JOB, &mut sink).await.unwrap();
    }
    assert_eq!(fractions.len(), 3);
    for (reported, expected) in fractions.iter().zip([0.2, 0.5, 1.0]) {
        assert!((reported - expected).abs() < 1e-6, "{fractions:?}");
    }
}

#[tokio::test]
async fn progress_across_a_smart_cut_never_goes_backwards_or_past_one() {
    let mut fractions = Vec::new();
    let host = SCRIPT.host().with_progress(|_| vec![0.1, 0.4, 1.0, 100.0]);
    {
        let mut sink = collect_fractions(&mut fractions);
        trim_with_sink(&host, JOB, &mut sink).await.unwrap();
    }
    assert!(!fractions.is_empty());
    assert!(fractions.iter().all(|fraction| (0.0..=1.0).contains(fraction)), "{fractions:?}");
    assert!(fractions.windows(2).all(|pair| pair[1] >= pair[0]), "{fractions:?}");
}

#[tokio::test]
async fn the_probes_report_no_progress() {
    let mut fractions = Vec::new();
    let host = SCRIPT.host();
    {
        let mut sink = collect_fractions(&mut fractions);
        trim_with_sink(&host, JOB, &mut sink).await.unwrap();
    }
    assert!(fractions.is_empty());
}

// ---------------------------------------------------------------------------
// Crop
// ---------------------------------------------------------------------------

const H264_STDERR: &str = "Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709), 1920x1080";
const HEVC_STDERR: &str = "Stream #0:0[0x1](und): Video: hevc (Main 10) (hvc1 / 0x31637668), yuv420p10le(tv), 3840x2160";
const VP9_STDERR: &str = "Stream #0:0(und): Video: vp9 (Profile 0), yuv420p(tv), 1280x720";
const RECT: CropRect = CropRect { x: 100, y: 50, width: 1280, height: 720 };

fn crop_host(probe: &'static str, encode: Result<FfmpegRun, RunnerError>) -> ScriptedHost {
    let encode = Mutex::new(Some(encode));
    ScriptedHost::new(move |args| {
        if is_stream_probe(args) {
            return run_probe(probe);
        }
        encode.lock().unwrap().take().unwrap_or_else(|| run_ok(""))
    })
}

async fn crop(host: &ScriptedHost, logs: &Logs) -> Result<(), EditFailure> {
    let mut sink = |_fraction: f64| ControlFlow::Continue(());
    run_crop(host, "/v/in.mp4", "/v/.tmp.mp4", RECT, &logs.sink(), &mut sink).await
}

#[tokio::test]
async fn a_crop_probes_the_source_and_encodes_with_the_matching_encoder() {
    let host = crop_host(H264_STDERR, run_ok(""));
    crop(&host, &Logs::new()).await.unwrap();
    let calls = host.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], stream_probe_args("/v/in.mp4"));
    assert_eq!(arg_after(&calls[1], "-c:v"), "libx264");
    assert_eq!(arg_after(&calls[1], "-pix_fmt"), "yuv420p");
    assert_eq!(arg_after(&calls[1], "-vf"), "crop=1280:720:100:50");
}

#[tokio::test]
async fn a_ten_bit_hevc_source_keeps_its_codec_and_bit_depth() {
    let host = crop_host(HEVC_STDERR, run_ok(""));
    crop(&host, &Logs::new()).await.unwrap();
    assert_eq!(arg_after(&host.calls()[1], "-c:v"), "libx265");
    assert_eq!(arg_after(&host.calls()[1], "-pix_fmt"), "yuv420p10le");
}

#[tokio::test]
async fn a_codec_with_no_encoder_falls_back_to_h264_with_a_safe_pixel_format() {
    let host = crop_host(VP9_STDERR, run_ok(""));
    crop(&host, &Logs::new()).await.unwrap();
    assert_eq!(arg_after(&host.calls()[1], "-c:v"), "libx264");
    assert_eq!(arg_after(&host.calls()[1], "-pix_fmt"), "yuv420p");
}

#[tokio::test]
async fn a_probe_that_cannot_run_still_crops_with_the_fallback_encoder() {
    let host = ScriptedHost::new(|args| if is_stream_probe(args) { run_cannot_start("ssh channel closed") } else { run_ok("") });
    let logs = Logs::new();
    crop(&host, &logs).await.unwrap();
    assert!(logs.has(LogLevel::Warn, "ssh channel closed"));
    assert_eq!(arg_after(&host.calls()[1], "-c:v"), "libx264");
}

#[tokio::test]
async fn a_failing_encode_reports_the_tail_of_stderr() {
    let host = crop_host(H264_STDERR, run_failed("lots of progress\nConversion failed!"));
    match crop(&host, &Logs::new()).await {
        Err(EditFailure::Failed(message)) => assert!(message.contains("Conversion failed!"), "{message}"),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn a_crop_that_exits_without_a_message_names_the_exit_code() {
    let host = crop_host(H264_STDERR, Ok(FfmpegRun { code: 2, stderr: String::new() }));
    assert_eq!(crop(&host, &Logs::new()).await, Err(EditFailure::Failed("ffmpeg exited 2".to_string())));
}

#[tokio::test]
async fn a_crop_reports_progress_against_the_duration_the_probe_printed() {
    let probe = "  Duration: 00:00:10.00, start: 0.000000, bitrate: 1000 kb/s\n  Stream #0:0: Video: h264 (High), yuv420p, 1920x1080";
    let host = crop_host(probe, run_ok("")).with_progress(|_| vec![2.5, 5.0, 10.0, 12.0]);
    let mut fractions = Vec::new();
    {
        let mut sink = collect_fractions(&mut fractions);
        run_crop(&host, "/v/in.mp4", "/v/.tmp.mp4", RECT, &Logs::new().sink(), &mut sink).await.unwrap();
    }
    assert_eq!(fractions.len(), 4);
    for (reported, expected) in fractions.iter().zip([0.25, 0.5, 1.0, 1.0]) {
        assert!((reported - expected).abs() < 1e-6, "{fractions:?}");
    }
}

#[tokio::test]
async fn a_crop_without_a_known_duration_reports_no_progress() {
    let host = crop_host(H264_STDERR, run_ok("")).with_progress(|_| vec![2.5, 5.0]);
    let mut fractions = Vec::new();
    {
        let mut sink = collect_fractions(&mut fractions);
        run_crop(&host, "/v/in.mp4", "/v/.tmp.mp4", RECT, &Logs::new().sink(), &mut sink).await.unwrap();
    }
    assert!(fractions.is_empty());
}

#[tokio::test]
async fn a_cancel_during_a_crop_is_a_cancel() {
    let probe = "  Duration: 00:00:10.00, start: 0\n  Stream #0:0: Video: h264 (High), yuv420p, 1920x1080";
    let host = crop_host(probe, run_ok("")).with_progress(|_| vec![1.0]);
    let mut cancel = |_fraction: f64| ControlFlow::Break(());
    let result = run_crop(&host, "/v/in.mp4", "/v/.tmp.mp4", RECT, &Logs::new().sink(), &mut cancel).await;
    assert_eq!(result, Err(EditFailure::Canceled));
    assert_eq!(host.canceled_runs(), 1);
}

// ---------------------------------------------------------------------------
// The crop rectangle the renderer sends
// ---------------------------------------------------------------------------

#[test]
fn a_whole_number_rectangle_is_accepted() {
    assert_eq!(
        parse_crop_rect(&json!({ "x": 100, "y": 50, "width": 1280, "height": 720 })),
        Some(CropRect { x: 100, y: 50, width: 1280, height: 720 })
    );
    assert_eq!(
        parse_crop_rect(&json!({ "x": 0, "y": 0, "width": 2, "height": 2 })),
        Some(CropRect { x: 0, y: 0, width: 2, height: 2 })
    );
}

#[test]
fn a_whole_number_written_with_a_fraction_part_of_zero_counts() {
    assert_eq!(
        parse_crop_rect(&json!({ "x": 1.0, "y": 2.0, "width": 640.0, "height": 360.0 })),
        Some(CropRect { x: 1, y: 2, width: 640, height: 360 })
    );
}

#[test]
fn a_rectangle_that_cannot_be_encoded_is_refused() {
    for value in [
        json!(null),
        json!("rect"),
        json!([1, 2, 3, 4]),
        json!({}),
        json!({ "x": 0, "y": 0, "width": 1280 }),
        json!({ "x": -1, "y": 0, "width": 10, "height": 10 }),
        json!({ "x": 0, "y": 0, "width": 1, "height": 10 }),
        json!({ "x": 0, "y": 0, "width": 10, "height": 1 }),
        json!({ "x": 0.5, "y": 0, "width": 10, "height": 10 }),
        json!({ "x": "0", "y": 0, "width": 10, "height": 10 }),
        json!({ "x": 0, "y": 0, "width": 10, "height": null }),
    ] {
        assert_eq!(parse_crop_rect(&value), None, "{value}");
    }
}
