//! Acceptance tests for the edit orchestration: request validation, the
//! temporary-file-then-move flow on the NAS and on this PC, failure cleanup,
//! cancel at every stage, the edit registry, and the ffmpeg host that runs
//! commands over SSH. Ported from the `remote:trim-video`, `rotate-video` and
//! `crop-video` handlers' behaviour in `electron/main.js`, plus the cancel and
//! progress they never had.

mod media_support;
mod remote_common;

use std::ops::ControlFlow;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use media_support::*;
use remote_common::*;
use serde_json::json;
use winraid_lib::desktop::logger::LogLevel;
use winraid_lib::media::edits::*;
use winraid_lib::media::ffmpeg::{
    combine_rotation, crop_args, encoder_for_codec, rotate_args, shell_from_args, stream_probe_args, CropRect, FfmpegProbe,
    Rotation,
};
use winraid_lib::media::ffmpeg_host::{exec_with_timeout, FfmpegHost, RunnerError, ServerHost};
use winraid_lib::remote::SessionErrorKind;

const NOW_MS: i64 = 1_700_000_000_123;

fn quiet(_level: LogLevel, _message: &str) {}

fn now() -> i64 {
    NOW_MS
}

fn nas_has_ffmpeg() -> FfmpegProbe {
    FfmpegProbe { available: true, version: Some("7.1".to_string()) }
}

fn nas_lacks_ffmpeg() -> FfmpegProbe {
    FfmpegProbe { available: false, version: None }
}

type Edit<'a> = EditEnv<'a, FakeNas, NasUploader<FakeNas>, ScriptedHost>;

// ---------------------------------------------------------------------------
// Request validation
// ---------------------------------------------------------------------------

#[test]
fn a_valid_trim_request_is_accepted() {
    let request = parse_trim_request(&json!({ "path": "/v/a.mp4", "outPath": "/v/b.mp4", "start": 1.5, "end": 8 })).unwrap();
    assert_eq!(
        request,
        EditRequest { path: "/v/a.mp4".into(), out_path: "/v/b.mp4".into(), kind: EditKind::Trim { start: 1.5, end: 8.0 } }
    );
    assert_eq!(request.kind.name(), "trim");
}

#[test]
fn a_trim_overwriting_the_file_in_place_is_accepted() {
    let request = parse_trim_request(&json!({ "path": "/v/a.mp4", "outPath": "/v/a.mp4", "start": 0, "end": 3 }));
    assert!(request.is_ok());
}

#[test]
fn a_trim_with_bad_paths_is_refused_before_the_range_is_looked_at() {
    for opts in [
        json!(null),
        json!("x"),
        json!({}),
        json!({ "path": "/v/a.mp4", "start": 0, "end": 3 }),
        json!({ "path": "v/a.mp4", "outPath": "/v/b.mp4", "start": 0, "end": 3 }),
        json!({ "path": "/v/../a.mp4", "outPath": "/v/b.mp4", "start": 0, "end": 3 }),
        json!({ "path": "/v/a.mp4", "outPath": "/v/b\n.mp4", "start": "nope", "end": 3 }),
    ] {
        assert_eq!(parse_trim_request(&opts), Err("Invalid remote path".to_string()), "{opts}");
    }
}

#[test]
fn a_trim_range_must_be_forward_and_non_negative() {
    for (start, end) in [(json!(5), json!(5)), (json!(5), json!(2)), (json!(-1), json!(2)), (json!("0"), json!(2)), (json!(0), json!(null))] {
        let opts = json!({ "path": "/v/a.mp4", "outPath": "/v/b.mp4", "start": start, "end": end });
        assert_eq!(parse_trim_request(&opts), Err("Invalid trim range".to_string()), "{opts}");
    }
}

#[test]
fn a_rotation_is_a_clockwise_quarter_turn() {
    for degrees in [90, 180, 270] {
        let request = parse_rotate_request(&json!({ "path": "/v/a.mp4", "outPath": "/v/b.mp4", "degrees": degrees })).unwrap();
        assert_eq!(request.kind, EditKind::Rotate { degrees });
        assert_eq!(request.kind.name(), "rotate");
    }
}

#[test]
fn any_other_rotation_is_refused() {
    for degrees in [json!(0), json!(45), json!(360), json!(-90), json!("90"), json!(null), json!(90.5)] {
        let opts = json!({ "path": "/v/a.mp4", "outPath": "/v/b.mp4", "degrees": degrees });
        assert_eq!(parse_rotate_request(&opts), Err("Invalid rotation".to_string()), "{opts}");
    }
    assert_eq!(parse_rotate_request(&json!({ "outPath": "/v/b.mp4", "degrees": 90 })), Err("Invalid remote path".to_string()));
}

#[test]
fn a_crop_carries_its_rectangle() {
    let request = parse_crop_request(&json!({
        "path": "/v/a.mp4", "outPath": "/v/b.mp4", "rect": { "x": 10, "y": 20, "width": 640, "height": 360 }
    }))
    .unwrap();
    assert_eq!(request.kind, EditKind::Crop { rect: CropRect { x: 10, y: 20, width: 640, height: 360 } });
    assert_eq!(request.kind.name(), "crop");
}

#[test]
fn a_crop_with_an_unusable_rectangle_is_refused() {
    for rect in [json!(null), json!({}), json!({ "x": 0, "y": 0, "width": 1, "height": 360 }), json!({ "x": -1, "y": 0, "width": 4, "height": 4 })] {
        let opts = json!({ "path": "/v/a.mp4", "outPath": "/v/b.mp4", "rect": rect });
        assert_eq!(parse_crop_request(&opts), Err("Invalid crop rectangle".to_string()), "{opts}");
    }
    assert_eq!(parse_crop_request(&json!({ "rect": { "x": 0, "y": 0, "width": 4, "height": 4 } })), Err("Invalid remote path".to_string()));
}

// ---------------------------------------------------------------------------
// The temporary file
// ---------------------------------------------------------------------------

#[test]
fn the_temporary_file_sits_beside_the_target_with_its_extension() {
    assert_eq!(temp_sibling_path("/mnt/user/v/clip.mp4", "trim", 5), "/mnt/user/v/.winraid-trim-5.mp4");
    assert_eq!(temp_sibling_path("/v/a b.MKV", "crop", 77), "/v/.winraid-crop-77.MKV");
    assert_eq!(temp_sibling_path("/v/clip.tar.gz", "rotate", 9), "/v/.winraid-rotate-9.gz");
}

#[test]
fn a_file_in_the_root_keeps_its_leading_slash() {
    assert_eq!(temp_sibling_path("/x.mp4", "trim", 5), "/.winraid-trim-5.mp4");
}

#[test]
fn a_target_with_no_extension_gets_none_and_a_dot_in_a_folder_is_not_one() {
    assert_eq!(temp_sibling_path("/v/clip", "trim", 5), "/v/.winraid-trim-5");
    assert_eq!(temp_sibling_path("/v.old/clip", "trim", 5), "/v.old/.winraid-trim-5");
}

// ---------------------------------------------------------------------------
// Reply shapes
// ---------------------------------------------------------------------------

#[test]
fn a_finished_edit_replies_with_its_path_and_a_trim_adds_whether_the_cut_is_exact() {
    let done = EditReply::Done { out_path: "/v/b.mp4".into(), exact: Some(true), uploaded_name: "b.mp4".into(), dest_dir: "/v".into() };
    assert_eq!(done.to_json(), json!({ "ok": true, "outPath": "/v/b.mp4", "exact": true }));
    let degraded = EditReply::Done { out_path: "/v/b.mp4".into(), exact: Some(false), uploaded_name: "b.mp4".into(), dest_dir: "/v".into() };
    assert_eq!(degraded.to_json(), json!({ "ok": true, "outPath": "/v/b.mp4", "exact": false }));
    let rotated = EditReply::Done { out_path: "/v/b.mp4".into(), exact: None, uploaded_name: "b.mp4".into(), dest_dir: "/v".into() };
    assert_eq!(rotated.to_json(), json!({ "ok": true, "outPath": "/v/b.mp4" }));
}

#[test]
fn a_failed_or_canceled_edit_replies_ok_false() {
    assert_eq!(EditReply::Failed("No space left on device".into()).to_json(), json!({ "ok": false, "error": "No space left on device" }));
    assert_eq!(EditReply::Canceled.to_json(), json!({ "ok": false, "canceled": true }));
}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

#[test]
fn a_file_being_edited_cannot_be_edited_again_until_it_finishes() {
    let registry = EditRegistry::new();
    registry.begin("conn1", "/v/a.mp4").unwrap();
    assert_eq!(registry.begin("conn1", "/v/a.mp4").err().as_deref(), Some("This file is already being edited"));
    // Another file, and the same path on another connection, are free.
    assert!(registry.begin("conn1", "/v/b.mp4").is_ok());
    assert!(registry.begin("conn2", "/v/a.mp4").is_ok());

    registry.finish("conn1", "/v/a.mp4");
    assert!(registry.begin("conn1", "/v/a.mp4").is_ok());
}

#[test]
fn a_cancel_sets_the_flag_of_that_edit_only() {
    let registry = EditRegistry::new();
    let first = registry.begin("conn1", "/v/a.mp4").unwrap();
    let second = registry.begin("conn1", "/v/b.mp4").unwrap();

    assert!(registry.cancel("conn1", "/v/a.mp4"));
    assert!(first.load(Ordering::SeqCst));
    assert!(!second.load(Ordering::SeqCst));
}

#[test]
fn canceling_nothing_is_false_and_a_finished_edit_cannot_be_canceled() {
    let registry = EditRegistry::new();
    assert!(!registry.cancel("conn1", "/v/a.mp4"));
    registry.begin("conn1", "/v/a.mp4").unwrap();
    registry.finish("conn1", "/v/a.mp4");
    assert!(!registry.cancel("conn1", "/v/a.mp4"));
}

// ---------------------------------------------------------------------------
// run_edit on the NAS
// ---------------------------------------------------------------------------

const SOURCE_TABLE: &str =
    "  Duration: 00:00:10.00, start: 0.000000, bitrate: 1000 kb/s\n  Stream #0:0: Video: h264 (High), yuv420p(tv), 1920x1080";

struct Nas {
    nas: Arc<FakeNas>,
    commands: Arc<Mutex<Vec<String>>>,
}

/// A NAS whose exec answers ffmpeg from `ffmpeg` (given the whole command) and
/// accepts everything else, recording every command.
fn nas_with(ffmpeg: impl Fn(&str) -> Result<winraid_lib::remote::ExecOutput, winraid_lib::remote::SessionError> + Send + Sync + 'static) -> Nas {
    let nas = FakeNas::new();
    nas.dir("/v").file("/v/a.mp4", b"original");
    let commands = Arc::new(Mutex::new(Vec::new()));
    let recorded = commands.clone();
    nas.on_exec(move |command| {
        recorded.lock().unwrap().push(command.to_string());
        if command.starts_with("ffmpeg ") {
            return ffmpeg(command);
        }
        ran("")
    });
    Nas { nas, commands }
}

impl Nas {
    fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

fn crop_request() -> EditRequest {
    EditRequest {
        path: "/v/a.mp4".into(),
        out_path: "/v/a_cropped.mp4".into(),
        kind: EditKind::Crop { rect: CropRect { x: 10, y: 20, width: 640, height: 360 } },
    }
}

fn answering_crop(command: &str) -> Result<winraid_lib::remote::ExecOutput, winraid_lib::remote::SessionError> {
    if command.contains("-vf") {
        return ran("frame= 1 time=00:00:05.00 bitrate=1kbits/s\n");
    }
    ran(SOURCE_TABLE)
}

async fn edit_on(nas: &Nas, request: &EditRequest, ffmpeg: FfmpegProbe, sink: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send)) -> EditReply {
    let uploader = NasUploader::new(nas.nas.clone());
    let env: Edit = EditEnv {
        session: &*nas.nas,
        uploader: &uploader,
        server_ffmpeg: ffmpeg,
        local: None,
        now_ms: &now,
        log: &quiet,
    };
    run_edit(&env, request, sink).await
}

fn never_cancel(_progress: EditProgress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

#[tokio::test]
async fn an_edit_on_the_nas_writes_a_hidden_sibling_then_moves_it_over_the_target() {
    let nas = nas_with(answering_crop);
    let request = crop_request();
    let reply = edit_on(&nas, &request, nas_has_ffmpeg(), &mut never_cancel).await;

    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert_eq!(
        reply,
        EditReply::Done { out_path: "/v/a_cropped.mp4".into(), exact: None, uploaded_name: "a_cropped.mp4".into(), dest_dir: "/v".into() }
    );
    let commands = nas.commands();
    let encode = commands.iter().find(|command| command.contains("-vf")).unwrap();
    assert!(encode.ends_with(" 2>&1"), "{encode}");
    assert!(encode.contains(&temp), "{encode}");
    let expected_mv = format!("mv -f -- '{temp}' '/v/a_cropped.mp4'");
    assert_eq!(commands.last().unwrap(), &expected_mv, "the move comes last: {commands:?}");
    assert!(!commands.iter().any(|command| command.contains("rm -f")));
}

#[tokio::test]
async fn the_crop_command_is_the_one_the_builder_produces() {
    let nas = nas_with(answering_crop);
    edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut never_cancel).await;

    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    let rect = CropRect { x: 10, y: 20, width: 640, height: 360 };
    let expected = format!(
        "{} 2>&1",
        shell_from_args(&crop_args("/v/a.mp4", &temp, rect, encoder_for_codec(Some("h264")).unwrap(), Some("yuv420p"))).unwrap()
    );
    assert!(nas.commands().contains(&expected), "{:?}", nas.commands());
}

#[tokio::test]
async fn an_edit_in_the_root_reports_the_root_as_its_folder() {
    let nas = nas_with(answering_crop);
    nas.nas.file("/a.mp4", b"original");
    let request = EditRequest { path: "/a.mp4".into(), out_path: "/b.mp4".into(), ..crop_request() };
    match edit_on(&nas, &request, nas_has_ffmpeg(), &mut never_cancel).await {
        EditReply::Done { uploaded_name, dest_dir, .. } => assert_eq!((uploaded_name.as_str(), dest_dir.as_str()), ("b.mp4", "/")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_rotation_adds_to_the_rotation_the_file_already_has() {
    let nas = nas_with(|command| {
        if command.contains("-metadata") || command.contains("-display_rotation") {
            return ran("");
        }
        ran("  Stream #0:0: Video: h264, yuv420p, 1280x720\n    Side data:\n      displaymatrix: rotation of -90.00 degrees")
    });
    let request = EditRequest {
        path: "/v/a.mp4".into(),
        out_path: "/v/a_rotated.mp4".into(),
        kind: EditKind::Rotate { degrees: 90 },
    };
    let reply = edit_on(&nas, &request, nas_has_ffmpeg(), &mut never_cancel).await;
    assert!(matches!(reply, EditReply::Done { .. }), "{reply:?}");

    // The file is rotated 90 clockwise already; 90 more is 180.
    let temp = temp_sibling_path("/v/a_rotated.mp4", "rotate", NOW_MS);
    let wanted = Rotation { degrees: combine_rotation(90, 90), modern: true };
    let expected = format!("{} 2>&1", shell_from_args(&rotate_args("/v/a.mp4", &temp, wanted).unwrap()).unwrap());
    assert!(nas.commands().contains(&expected), "{:?}", nas.commands());
    // One probe, one rotate, one move.
    assert_eq!(nas.commands().len(), 3, "{:?}", nas.commands());
}

#[tokio::test]
async fn an_old_ffmpeg_on_the_nas_gets_the_legacy_rotation_tag() {
    let nas = nas_with(|command| if command.contains("-metadata") { ran("") } else { ran("  Stream #0:0: Video: h264, yuv420p, 1280x720") });
    let request = EditRequest { path: "/v/a.mp4".into(), out_path: "/v/b.mp4".into(), kind: EditKind::Rotate { degrees: 270 } };
    let old = FfmpegProbe { available: true, version: Some("4.4.1".to_string()) };
    edit_on(&nas, &request, old, &mut never_cancel).await;

    let temp = temp_sibling_path("/v/b.mp4", "rotate", NOW_MS);
    let wanted = Rotation { degrees: 270, modern: false };
    let expected = format!("{} 2>&1", shell_from_args(&rotate_args("/v/a.mp4", &temp, wanted).unwrap()).unwrap());
    assert!(nas.commands().contains(&expected), "{:?}", nas.commands());
}

#[tokio::test]
async fn a_failing_ffmpeg_fails_the_edit_and_deletes_the_temporary_file() {
    let nas = nas_with(|command| {
        if command.contains("-vf") {
            return ran("Conversion failed!\nNo space left on device").map(|mut output| {
                output.code = 1;
                output
            });
        }
        ran(SOURCE_TABLE)
    });
    let reply = edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut never_cancel).await;

    match reply {
        EditReply::Failed(message) => assert!(message.contains("No space left on device"), "{message}"),
        other => panic!("{other:?}"),
    }
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert!(nas.commands().contains(&format!("rm -f -- '{temp}'")), "{:?}", nas.commands());
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")), "the target is never touched");
}

#[tokio::test]
async fn a_failing_move_reports_the_moves_message_and_cleans_up() {
    let nas = nas_with(answering_crop);
    let recorded = nas.commands.clone();
    nas.nas.on_exec(move |command| {
        recorded.lock().unwrap().push(command.to_string());
        if command.starts_with("mv ") {
            return exited(1, "mv: cannot move: Permission denied\n");
        }
        if command.starts_with("ffmpeg ") {
            return answering_crop(command);
        }
        ran("")
    });
    let reply = edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut never_cancel).await;

    assert_eq!(reply, EditReply::Failed("mv: cannot move: Permission denied".to_string()));
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert!(nas.commands().contains(&format!("rm -f -- '{temp}'")));
}

#[tokio::test]
async fn a_failing_move_with_no_message_still_says_what_failed() {
    for (request, word) in [
        (crop_request(), "cropped"),
        (EditRequest { kind: EditKind::Rotate { degrees: 90 }, out_path: "/v/b.mp4".into(), ..crop_request() }, "rotated"),
        (EditRequest { kind: EditKind::Trim { start: 0.0, end: 3.0 }, out_path: "/v/c.mp4".into(), ..crop_request() }, "trimmed"),
    ] {
        let nas = nas_with(|_| ran(SOURCE_TABLE));
        let recorded = nas.commands.clone();
        nas.nas.on_exec(move |command| {
            recorded.lock().unwrap().push(command.to_string());
            if command.starts_with("mv ") {
                return exited(1, "");
            }
            ran(SOURCE_TABLE)
        });
        let reply = edit_on(&nas, &request, nas_has_ffmpeg(), &mut never_cancel).await;
        assert_eq!(reply, EditReply::Failed(format!("Could not finalize {word} file")), "{request:?}");
    }
}

#[tokio::test]
async fn a_connection_lost_mid_edit_fails_the_edit() {
    let nas = nas_with(|command| {
        if command.contains("-vf") {
            return Err(channel_lost("Connection lost"));
        }
        ran(SOURCE_TABLE)
    });
    let reply = edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut never_cancel).await;
    assert!(matches!(&reply, EditReply::Failed(message) if message.contains("Connection lost")), "{reply:?}");
}

#[tokio::test]
async fn with_no_ffmpeg_anywhere_the_edit_says_so_and_touches_nothing() {
    let nas = nas_with(|_| ran(""));
    let reply = edit_on(&nas, &crop_request(), nas_lacks_ffmpeg(), &mut never_cancel).await;
    assert_eq!(reply, EditReply::Failed("ffmpeg is not available on the NAS or this PC.".to_string()));
    assert!(nas.commands().is_empty(), "{:?}", nas.commands());
}

#[tokio::test]
async fn encoding_progress_arrives_as_a_fraction_of_the_duration() {
    let nas = nas_with(|command| {
        if command.contains("-vf") {
            return ran("frame= 1 time=00:00:02.50 bitrate=1kbits/s\nframe= 2 time=00:00:05.00 bitrate=1kbits/s\n");
        }
        ran(SOURCE_TABLE)
    });
    let mut seen: Vec<EditProgress> = Vec::new();
    let mut sink = |progress: EditProgress| {
        seen.push(progress);
        ControlFlow::Continue(())
    };
    edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut sink).await;

    let fractions: Vec<f64> = seen.iter().filter(|progress| progress.phase == EditPhase::Encode).filter_map(|progress| progress.fraction).collect();
    assert_eq!(fractions.len(), 2, "{seen:?}");
    assert!((fractions[0] - 0.25).abs() < 1e-6 && (fractions[1] - 0.5).abs() < 1e-6, "{fractions:?}");
    assert!(seen.iter().all(|progress| progress.phase == EditPhase::Encode), "a NAS edit has no download or upload");
}

#[tokio::test]
async fn a_cancel_while_encoding_stops_the_edit_removes_the_temporary_file_and_never_moves_it() {
    let nas = nas_with(|command| {
        if command.contains("-vf") {
            return ran("frame= 1 time=00:00:02.50 bitrate=1kbits/s\nframe= 2 time=00:00:05.00 bitrate=1kbits/s\n");
        }
        ran(SOURCE_TABLE)
    });
    let mut cancel_on_first_report = |progress: EditProgress| {
        if progress.phase == EditPhase::Encode {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let reply = edit_on(&nas, &crop_request(), nas_has_ffmpeg(), &mut cancel_on_first_report).await;

    assert_eq!(reply, EditReply::Canceled);
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert!(nas.commands().contains(&format!("rm -f -- '{temp}'")), "{:?}", nas.commands());
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")));
}

// ---------------------------------------------------------------------------
// run_edit on this PC
// ---------------------------------------------------------------------------

struct Local {
    work: tempfile::TempDir,
    host: ScriptedHost,
}

/// A local ffmpeg that writes `edited` to whatever output it is given.
fn local_host() -> ScriptedHost {
    ScriptedHost::new(|args| {
        if is_stream_probe(args) {
            return run_probe(SOURCE_TABLE);
        }
        std::fs::write(args.last().unwrap(), b"edited").unwrap();
        run_ok("")
    })
}

fn local() -> Local {
    Local { work: tempfile::tempdir().unwrap(), host: local_host() }
}

fn work_files(work: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(work).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

async fn edit_locally(
    nas: &Nas,
    uploader: &NasUploader<FakeNas>,
    local: &Local,
    request: &EditRequest,
    sink: &mut (dyn FnMut(EditProgress) -> ControlFlow<()> + Send),
) -> EditReply {
    let env = EditEnv {
        session: &*nas.nas,
        uploader,
        server_ffmpeg: nas_lacks_ffmpeg(),
        local: Some(LocalEdit { host: &local.host, version: Some("8.1.2".to_string()), work_dir: local.work.path() }),
        now_ms: &now,
        log: &quiet,
    };
    run_edit(&env, request, sink).await
}

#[tokio::test]
async fn without_ffmpeg_on_the_nas_the_file_is_edited_here_and_sent_back() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut never_cancel).await;

    assert!(matches!(reply, EditReply::Done { .. }), "{reply:?}");
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    // Pulled down, edited, pushed to the hidden sibling, moved into place.
    assert_eq!(nas.nas.calls_of("download"), ["download /v/a.mp4"]);
    assert_eq!(uploader.uploads.lock().unwrap().iter().map(|(_, remote)| remote.clone()).collect::<Vec<_>>(), [temp.as_str()]);
    assert_eq!(nas.nas.content(&temp), Some(b"edited".to_vec()));
    assert_eq!(nas.commands().last().unwrap(), &format!("mv -f -- '{temp}' '/v/a_cropped.mp4'"));
    assert!(!nas.commands().iter().any(|command| command.starts_with("ffmpeg ")), "nothing runs on the NAS");
    assert!(work_files(local.work.path()).is_empty(), "both local copies are removed: {:?}", work_files(local.work.path()));
}

#[tokio::test]
async fn the_local_copies_are_named_by_the_clock_and_keep_the_extension() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    edit_locally(&nas, &uploader, &local, &crop_request(), &mut never_cancel).await;

    let calls = local.host.calls();
    let probe = &calls[0];
    assert_eq!(probe, &stream_probe_args(&local.work.path().join(format!("in-{NOW_MS}.mp4")).to_string_lossy()));
    assert_eq!(calls[1].last().unwrap(), &local.work.path().join(format!("out-{NOW_MS}.mp4")).to_string_lossy().to_string());
}

#[tokio::test]
async fn a_local_edit_reports_download_encode_and_upload_in_that_order() {
    let nas = nas_with(|_| ran(""));
    let local = Local { work: tempfile::tempdir().unwrap(), host: local_host().with_progress(|_| vec![2.5, 5.0]) };
    let uploader = NasUploader::new(nas.nas.clone());
    let mut phases: Vec<EditPhase> = Vec::new();
    let mut sink = |progress: EditProgress| {
        if phases.last() != Some(&progress.phase) {
            phases.push(progress.phase);
        }
        ControlFlow::Continue(())
    };
    edit_locally(&nas, &uploader, &local, &crop_request(), &mut sink).await;
    assert_eq!(phases, [EditPhase::Download, EditPhase::Encode, EditPhase::Upload]);
}

#[tokio::test]
async fn a_local_rotation_probes_the_downloaded_copy_and_rotates_it_by_the_pinned_version() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    let request = EditRequest { kind: EditKind::Rotate { degrees: 90 }, out_path: "/v/b.mp4".into(), ..crop_request() };
    edit_locally(&nas, &uploader, &local, &request, &mut never_cancel).await;

    let input = local.work.path().join(format!("in-{NOW_MS}.mp4")).to_string_lossy().to_string();
    let output = local.work.path().join(format!("out-{NOW_MS}.mp4")).to_string_lossy().to_string();
    assert_eq!(local.host.calls(), vec![stream_probe_args(&input), rotate_args(&input, &output, Rotation { degrees: 90, modern: true }).unwrap()]);
}

#[tokio::test]
async fn a_local_ffmpeg_failure_cleans_both_machines_and_leaves_the_target() {
    let nas = nas_with(|_| ran(""));
    let local = Local {
        work: tempfile::tempdir().unwrap(),
        host: ScriptedHost::new(|args| if is_stream_probe(args) { run_probe(SOURCE_TABLE) } else { run_failed("Invalid data found") }),
    };
    let uploader = NasUploader::new(nas.nas.clone());
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut never_cancel).await;

    assert!(matches!(&reply, EditReply::Failed(message) if message.contains("Invalid data found")), "{reply:?}");
    assert!(uploader.uploads.lock().unwrap().is_empty());
    assert!(work_files(local.work.path()).is_empty());
    assert_eq!(nas.nas.content("/v/a.mp4"), Some(b"original".to_vec()));
}

#[tokio::test]
async fn a_download_that_fails_fails_the_edit_with_nothing_left_behind() {
    let nas = nas_with(|_| ran(""));
    nas.nas.fail(Op::Download, "/v/a.mp4", channel_lost("Connection lost"));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut never_cancel).await;

    assert!(matches!(&reply, EditReply::Failed(message) if message.contains("Connection lost")), "{reply:?}");
    assert!(local.host.calls().is_empty(), "ffmpeg never started");
    assert!(work_files(local.work.path()).is_empty());
}

#[tokio::test]
async fn an_upload_that_fails_fails_the_edit_and_cleans_up_both_machines() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    *uploader.fail_with.lock().unwrap() = Some(channel_lost("Connection lost"));
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut never_cancel).await;

    assert!(matches!(&reply, EditReply::Failed(message) if message.contains("Connection lost")), "{reply:?}");
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert!(nas.commands().contains(&format!("rm -f -- '{temp}'")));
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")));
    assert!(work_files(local.work.path()).is_empty());
}

#[tokio::test]
async fn a_cancel_during_the_download_stops_before_ffmpeg_and_cleans_up() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    let mut cancel_at_download = |progress: EditProgress| {
        if progress.phase == EditPhase::Download {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut cancel_at_download).await;

    assert_eq!(reply, EditReply::Canceled);
    assert!(local.host.calls().is_empty());
    assert!(uploader.uploads.lock().unwrap().is_empty());
    assert!(work_files(local.work.path()).is_empty());
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")));
}

#[tokio::test]
async fn a_cancel_while_encoding_locally_stops_ffmpeg_and_cleans_up() {
    let nas = nas_with(|_| ran(""));
    let local = Local { work: tempfile::tempdir().unwrap(), host: local_host().with_progress(|_| vec![1.0, 2.0]) };
    let uploader = NasUploader::new(nas.nas.clone());
    let mut cancel_when_encoding = |progress: EditProgress| {
        if progress.phase == EditPhase::Encode {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut cancel_when_encoding).await;

    assert_eq!(reply, EditReply::Canceled);
    assert_eq!(local.host.canceled_runs(), 1);
    assert!(uploader.uploads.lock().unwrap().is_empty());
    assert!(work_files(local.work.path()).is_empty());
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")));
}

#[tokio::test]
async fn a_cancel_during_the_upload_removes_the_partial_file_on_the_nas() {
    let nas = nas_with(|_| ran(""));
    let local = local();
    let uploader = NasUploader::new(nas.nas.clone());
    let mut cancel_when_uploading = |progress: EditProgress| {
        if progress.phase == EditPhase::Upload {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let reply = edit_locally(&nas, &uploader, &local, &crop_request(), &mut cancel_when_uploading).await;

    assert_eq!(reply, EditReply::Canceled);
    let temp = temp_sibling_path("/v/a_cropped.mp4", "crop", NOW_MS);
    assert!(nas.commands().contains(&format!("rm -f -- '{temp}'")), "{:?}", nas.commands());
    assert!(!nas.commands().iter().any(|command| command.starts_with("mv ")));
    assert!(work_files(local.work.path()).is_empty());
    assert_eq!(nas.nas.content("/v/a.mp4"), Some(b"original".to_vec()));
}

// ---------------------------------------------------------------------------
// ServerHost and exec_with_timeout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_server_run_appends_a_stderr_redirect_and_collects_the_output() {
    let nas = FakeNas::new();
    nas.on_exec(|_| exited(0, "").map(|mut output| {
        output.stdout = "ffmpeg version 7.1\nframe= 1 time=00:00:01.00 bitrate=1kbits/s\n".to_string();
        output
    }));
    let host = ServerHost::new(&*nas);
    let mut seconds = Vec::new();
    let mut sink = |value: f64| {
        seconds.push(value);
        ControlFlow::Continue(())
    };
    let run = host.run(&strs(&["-nostdin", "-i", "/v/a b.mp4"]), &mut sink).await.unwrap();

    assert_eq!(nas.commands(), ["ffmpeg -nostdin -i '/v/a b.mp4' 2>&1"]);
    assert_eq!(run.code, 0);
    assert!(run.stderr.contains("ffmpeg version 7.1"));
    assert_eq!(seconds, [1.0]);
}

#[tokio::test]
async fn a_server_run_that_exits_non_zero_is_an_ok_with_its_code() {
    let nas = FakeNas::new();
    nas.on_exec(|_| Ok(winraid_lib::remote::ExecOutput { code: 1, stdout: "Conversion failed!".to_string(), stderr: String::new() }));
    let host = ServerHost::new(&*nas);
    let run = host.run(&strs(&["-i", "/v/a.mp4"]), &mut |_| ControlFlow::Continue(())).await.unwrap();
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("Conversion failed!"));
}

#[tokio::test]
async fn a_server_run_cancels_when_the_sink_breaks() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran("frame= 1 time=00:00:01.00 bitrate=1kbits/s\nframe= 2 time=00:00:02.00 bitrate=1kbits/s\n"));
    nas.set_stream_chunk(20);
    let host = ServerHost::new(&*nas);
    let result = host.run(&strs(&["-i", "/v/a.mp4"]), &mut |_| ControlFlow::Break(())).await;
    assert_eq!(result.err(), Some(RunnerError::Canceled));
}

#[tokio::test]
async fn a_server_run_refuses_an_argument_the_shell_line_cannot_carry() {
    let nas = FakeNas::new();
    nas.on_exec(|_| ran(""));
    let host = ServerHost::new(&*nas);
    let result = host.run(&strs(&["-i", "/v/a\nb.mp4"]), &mut |_| ControlFlow::Continue(())).await;
    assert!(matches!(result, Err(RunnerError::Failed(_))), "{result:?}");
    assert!(nas.commands().is_empty(), "nothing was run");
}

#[tokio::test]
async fn a_server_run_whose_connection_drops_fails() {
    let nas = FakeNas::new();
    nas.on_exec(|_| Err(channel_lost("Connection lost")));
    let host = ServerHost::new(&*nas);
    let result = host.run(&strs(&["-i", "/v/a.mp4"]), &mut |_| ControlFlow::Continue(())).await;
    assert!(matches!(&result, Err(RunnerError::Failed(message)) if message.contains("Connection lost")), "{result:?}");
}

#[tokio::test]
async fn a_server_run_past_its_deadline_fails_with_the_command_in_the_message() {
    let session = HangingSession;
    let mut host = ServerHost::new(&session);
    host.timeout = Duration::from_millis(50);
    let result = host.run(&strs(&["-i", "/v/a.mp4"]), &mut |_| ControlFlow::Continue(())).await;
    match result {
        Err(RunnerError::Failed(message)) => {
            assert!(message.starts_with("SSH exec timed out after 50ms: "), "{message}");
            assert!(message.contains("ffmpeg"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_server_removes_a_file_quietly() {
    let nas = FakeNas::new();
    nas.on_exec(|_| exited(1, "rm: cannot remove: No such file"));
    let host = ServerHost::new(&*nas);
    host.remove_file("/v/it's.tmp").await;
    assert_eq!(nas.commands(), ["rm -f -- '/v/it'\\''s.tmp'"]);

    let broken = FakeNas::new();
    broken.on_exec(|_| Err(channel_lost("Connection lost")));
    ServerHost::new(&*broken).remove_file("/v/a.tmp").await;
}

#[tokio::test]
async fn a_command_past_its_deadline_is_an_error_naming_the_time_and_the_command() {
    let error = exec_with_timeout(&HangingSession, "sleep 99", Duration::from_millis(30)).await.unwrap_err();
    assert_eq!(error.kind, SessionErrorKind::Other);
    assert_eq!(error.message, "SSH exec timed out after 30ms: sleep 99");
}

#[tokio::test]
async fn a_command_inside_its_deadline_returns_its_output_even_when_it_fails() {
    let nas = FakeNas::new();
    nas.on_exec(|_| exited(2, "boom"));
    let output = exec_with_timeout(&*nas, "false", Duration::from_secs(5)).await.unwrap();
    assert_eq!((output.code, output.stderr.as_str()), (2, "boom"));
}
