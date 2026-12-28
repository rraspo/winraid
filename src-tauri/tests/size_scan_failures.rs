//! Acceptance tests for how the size scanner fails and stops: connection
//! refused or lost, an unreadable root, a folder `du` cannot size, a missing
//! or refused exec channel, a hung command, cancel mid-scan, and a newer scan
//! superseding an older one.
//!
//! The rule under test: a folder that could not be sized is flagged `failed`
//! and its path and reason are logged, never a silent `0 B`; a scan that
//! fails names the folder and the reason.

mod engine_support;
mod remote_common;

use std::sync::Arc;
use std::time::Duration;

use engine_support::*;
use remote_common::{channel_lost, exec_refused, exited, permission_denied, ran, FakeNas, Op};
use serde_json::{json, Value};
use winraid_lib::size::scan::{ScanError, ScanOptions, SizeScanner};

const ROOT: &str = "/mnt/data";

fn data_nas() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.dir("/mnt/data/Docs").dir("/mnt/data/Photos").dir("/mnt/data/Private");
    nas.file("/mnt/data/notes.txt", vec![0u8; 2048]);
    nas
}

fn data_script() -> ExecScript {
    ExecScript::new().size_kb("/mnt/data/Docs", 512).size_kb("/mnt/data/Photos", 5120).size_kb("/mnt/data/Private", 64)
}

#[allow(dead_code)]
struct Rig {
    nas: Arc<FakeNas>,
    session: Arc<ScriptedSession>,
    provider: Arc<FixedProvider>,
    events: Arc<Events>,
    logs: Arc<Logs>,
    scanner: Arc<SizeScanner<FixedProvider>>,
}

fn rig_with(nas: Arc<FakeNas>, script: Option<ExecScript>, options: ScanOptions) -> Rig {
    if let Some(script) = script {
        script.install(&nas);
    }
    let session = ScriptedSession::new(nas.clone());
    let provider = FixedProvider::with("c1", session.clone());
    let events = Events::new();
    let logs = Logs::new();
    let scanner = scanner_with(&provider, &events, &logs, options);
    Rig { nas, session, provider, events, logs, scanner }
}

fn rig(nas: Arc<FakeNas>, script: ExecScript) -> Rig {
    rig_with(nas, Some(script), quick_options())
}

fn failed(rig: &Rig, path: &str) -> Value {
    let entry = rig.events.final_entry(ROOT, path).unwrap_or_else(|| panic!("no entry for {path}"));
    assert_eq!(entry["status"], json!("failed"), "{path} is flagged failed: {entry}");
    assert_eq!(entry["sizeKb"], json!(0));
    entry
}

// ---- connection ----

#[tokio::test]
async fn a_connection_that_cannot_be_opened_fails_the_scan_visibly() {
    let provider = FixedProvider::new();
    let (events, logs) = (Events::new(), Logs::new());
    let scanner = scanner_for(&provider, &events, &logs);
    let outcome = scanner.scan("c1", ROOT).await;
    assert_eq!(outcome, Err(ScanError("Connection unavailable".to_string())));
    let errors = events.on("size:error");
    assert_eq!(errors.len(), 1, "the renderer is told, it does not wait for its watchdog");
    assert_eq!(errors[0].payload(), json!({ "connectionId": "c1", "error": "Connection unavailable" }));
    assert_eq!(events.on("size:done").len(), 0);
    assert!(!scanner.is_scanning("c1"));
}

#[tokio::test]
async fn a_drill_on_a_connection_that_cannot_be_opened_returns_the_error_only() {
    let provider = FixedProvider::new();
    let (events, logs) = (Events::new(), Logs::new());
    let scanner = scanner_for(&provider, &events, &logs);
    assert_eq!(scanner.scan_subtree("c1", ROOT).await, Err(ScanError("Connection unavailable".to_string())));
    assert_eq!(events.len(), 0);
}

#[tokio::test]
async fn an_unreadable_root_fails_the_scan_naming_the_folder_and_the_reason() {
    let nas = data_nas();
    nas.fail(Op::ReadDir, ROOT, permission_denied());
    let rig = rig(nas, data_script());
    let outcome = rig.scanner.scan("c1", ROOT).await;
    assert_eq!(outcome, Err(ScanError("Could not read /mnt/data: Permission denied".to_string())));
    let errors = rig.events.on("size:error");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].payload(), json!({ "connectionId": "c1", "error": "Could not read /mnt/data: Permission denied" }));
    assert_eq!(rig.events.on("size:done").len(), 0);
    assert_eq!(rig.events.on("size:level").len(), 0);
    assert!(rig.nas.commands().iter().all(|command| !command.starts_with("du ")), "nothing is sized");
}

#[tokio::test]
async fn a_root_that_does_not_exist_is_named_in_the_error() {
    let rig = rig(data_nas(), data_script());
    let outcome = rig.scanner.scan("c1", "/mnt/gone").await;
    assert_eq!(outcome, Err(ScanError("Could not read /mnt/gone: No such file".to_string())));
}

#[tokio::test]
async fn a_failed_scan_is_unregistered_and_the_next_one_runs() {
    let nas = data_nas();
    nas.fail(Op::ReadDir, ROOT, permission_denied());
    let rig = rig(nas, data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap_err();
    assert!(!rig.scanner.is_scanning("c1"));
    rig.scanner.scan("c1", "/mnt/data/Docs").await.unwrap();
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn an_unreadable_drill_names_the_folder_and_the_reason_without_a_scan_error_event() {
    let nas = data_nas();
    nas.fail(Op::ReadDir, "/mnt/data/Private", permission_denied());
    let rig = rig(nas, data_script());
    let outcome = rig.scanner.scan_subtree("c1", "/mnt/data/Private").await;
    assert_eq!(outcome, Err(ScanError("Could not read /mnt/data/Private: Permission denied".to_string())));
    assert_eq!(rig.events.len(), 0);
}

// ---- a folder that cannot be sized ----

#[tokio::test]
async fn a_folder_du_cannot_read_is_flagged_failed_never_a_silent_zero() {
    let denied = exited(1, "du: cannot read directory '/mnt/data/Private': Permission denied");
    let rig = rig(data_nas(), data_script().du_reply("/mnt/data/Private", denied));
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));

    let entry = failed(&rig, "/mnt/data/Private");
    assert_eq!(entry["type"], json!("dir"));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512), "the others are unaffected");
    assert_eq!(rig.events.on("size:done").len(), 1, "the scan still completes");
    assert!(
        rig.logs.any_containing("warn", &["/mnt/data/Private", "Permission denied"]),
        "the path and the reason are logged: {:?}",
        rig.logs.all()
    );
}

#[tokio::test]
async fn a_du_that_prints_nothing_parseable_fails_the_folder() {
    let rig = rig(data_nas(), data_script().du_reply("/mnt/data/Docs", ran("total: lots\n")));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    failed(&rig, "/mnt/data/Docs");
    assert!(rig.logs.any_containing("warn", &["/mnt/data/Docs"]));
}

#[tokio::test]
async fn a_du_that_prints_nothing_at_all_fails_the_folder() {
    let rig = rig(data_nas(), data_script().du_reply("/mnt/data/Docs", ran("")));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    failed(&rig, "/mnt/data/Docs");
}

#[tokio::test]
async fn du_missing_on_the_remote_fails_every_folder_with_the_reason_logged() {
    let missing = exited(127, "sh: du: command not found");
    let script = ExecScript::new()
        .du_reply("/mnt/data/Docs", missing.clone())
        .du_reply("/mnt/data/Photos", missing.clone())
        .du_reply("/mnt/data/Private", missing);
    let rig = rig(data_nas(), script);
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));
    for path in ["/mnt/data/Docs", "/mnt/data/Photos", "/mnt/data/Private"] {
        failed(&rig, path);
        assert!(rig.logs.any_containing("warn", &[path, "command not found"]), "{path}: {:?}", rig.logs.all());
    }
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/notes.txt").unwrap()["sizeKb"], json!(2), "files are still listed");
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn a_connection_without_ssh_exec_fails_each_folder_and_still_lists_the_level() {
    let rig = rig_with(data_nas(), None, quick_options());
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));
    for path in ["/mnt/data/Docs", "/mnt/data/Photos", "/mnt/data/Private"] {
        failed(&rig, path);
    }
    assert!(rig.logs.at("warn").len() >= 3, "one warning per folder: {:?}", rig.logs.all());
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn a_server_that_refuses_the_exec_channel_fails_each_folder_with_the_servers_reason() {
    let nas = data_nas();
    nas.on_exec(|_| Err(exec_refused()));
    let rig = rig_with(nas, None, quick_options());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    failed(&rig, "/mnt/data/Docs");
    assert!(rig.logs.any_containing("warn", &["/mnt/data/Docs", "exec denied"]), "{:?}", rig.logs.all());
}

#[tokio::test]
async fn a_connection_lost_while_sizing_one_folder_fails_only_that_folder() {
    let script = data_script().du_reply("/mnt/data/Photos", Err(channel_lost("Connection lost")));
    let rig = rig(data_nas(), script);
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));
    failed(&rig, "/mnt/data/Photos");
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
    assert!(rig.logs.any_containing("warn", &["/mnt/data/Photos", "Connection lost"]));
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn a_du_that_exits_non_zero_but_printed_a_size_reports_it_and_logs_the_problem() {
    let partial = Ok(winraid_lib::remote::ExecOutput {
        code: 1,
        stdout: "256\t/mnt/data/Docs\n".to_string(),
        stderr: "du: cannot read directory '/mnt/data/Docs/locked': Permission denied\n".to_string(),
    });
    let rig = rig(data_nas(), data_script().du_reply("/mnt/data/Docs", partial));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let entry = rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap();
    assert_eq!(entry["sizeKb"], json!(256));
    assert!(entry.get("status").is_none());
    assert!(rig.logs.any_containing("warn", &["/mnt/data/Docs", "Permission denied"]), "{:?}", rig.logs.all());
}

#[tokio::test]
async fn a_folder_name_with_a_control_character_is_failed_without_reaching_a_shell() {
    let nas = data_nas();
    nas.dir("/mnt/data/bad\nname");
    let rig = rig(nas, data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    failed(&rig, "/mnt/data/bad\nname");
    assert!(rig.nas.commands().iter().all(|command| !command.contains("bad")), "never put on a command line");
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
}

#[tokio::test]
async fn a_hung_command_times_out_fails_its_folder_and_frees_its_slot() {
    let nas = FakeNas::new();
    let mut script = ExecScript::new();
    for index in 0..6 {
        let path = format!("/mnt/data/d{index}");
        nas.dir(&path);
        script = script.size_kb(&path, 10);
    }
    let options = ScanOptions { exec_timeout: Duration::from_millis(80), ..quick_options() };
    let rig = rig_with(nas, Some(script), options);
    rig.session.stall_exec("du -skx '/mnt/data/d0'");
    let started = std::time::Instant::now();
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));
    assert!(started.elapsed() < Duration::from_secs(10));
    failed(&rig, "/mnt/data/d0");
    assert!(rig.logs.any_containing("warn", &["/mnt/data/d0", "timed out"]), "{:?}", rig.logs.all());
    for index in 1..6 {
        assert_eq!(rig.events.final_entry(ROOT, &format!("/mnt/data/d{index}")).unwrap()["sizeKb"], json!(10));
    }
    assert_eq!(rig.events.on("size:done").len(), 1);
}

// ---- cancel ----

#[tokio::test]
async fn cancel_stops_the_scan_before_it_starts_more_commands_and_emits_no_done() {
    let nas = FakeNas::new();
    let mut script = ExecScript::new();
    for index in 0..8 {
        let path = format!("/mnt/data/d{index}");
        nas.dir(&path);
        script = script.size_kb(&path, 1);
    }
    let holder: Arc<std::sync::OnceLock<Arc<SizeScanner<FixedProvider>>>> = Arc::new(std::sync::OnceLock::new());
    let hook_holder = holder.clone();
    let script = script.on_command(move |command| {
        if command.starts_with("du ") {
            if let Some(scanner) = hook_holder.get() {
                scanner.cancel("c1");
            }
        }
    });
    let rig = rig(nas, script);
    holder.set(rig.scanner.clone()).ok();

    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()), "a cancelled scan is not an error");
    let sized = rig.nas.commands().iter().filter(|command| command.starts_with("du ")).count();
    assert!(sized <= 4, "folders still queued behind the limiter never start: {sized}");
    assert_eq!(rig.events.on("size:done").len(), 0);
    assert_eq!(rig.events.on("size:level").len(), 1, "only the listing, no size lands after the cancel");
    assert_eq!(rig.events.on("size:error").len(), 0);
    assert!(!rig.scanner.is_scanning("c1"));
}

#[tokio::test]
async fn cancel_from_the_renderer_while_a_command_is_in_flight_drops_its_result() {
    let rig = rig(data_nas(), data_script());
    let gate = rig.session.gate_exec("du -skx");
    let running = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", ROOT).await })
    };
    wait_for_blocked(&rig.session, 3, &running).await;
    rig.scanner.cancel("c1");
    gate.open();
    assert_eq!(running.await.unwrap(), Ok(()));
    assert_eq!(rig.events.on("size:level").len(), 1);
    assert_eq!(rig.events.on("size:done").len(), 0);
    assert!(!rig.scanner.is_scanning("c1"));
}

#[tokio::test]
async fn cancelling_a_connection_with_no_scan_does_nothing() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.cancel("c1");
    rig.scanner.cancel("unknown");
    assert_eq!(rig.events.len(), 0);
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.events.on("size:done").len(), 1, "an earlier cancel does not poison the next scan");
}

#[tokio::test]
async fn a_scan_after_a_cancelled_one_completes_normally() {
    let rig = rig(data_nas(), data_script());
    let gate = rig.session.gate_exec("du -skx");
    let first = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", ROOT).await })
    };
    wait_for_blocked(&rig.session, 3, &first).await;
    rig.scanner.cancel("c1");
    gate.open();
    first.await.unwrap().unwrap();
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn cancel_does_not_stop_an_on_demand_drill() {
    let rig = rig(data_nas(), data_script());
    let gate = rig.session.gate_exec("du -skx");
    let drill = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan_subtree("c1", ROOT).await })
    };
    wait_for_blocked(&rig.session, 3, &drill).await;
    rig.scanner.cancel("c1");
    gate.open();
    assert_eq!(drill.await.unwrap(), Ok(()));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
}

// ---- a newer scan supersedes an older one ----

fn two_roots_nas() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.dir("/a/x").dir("/a/y").dir("/b/x");
    nas
}

fn two_roots_script() -> ExecScript {
    ExecScript::new().size_kb("/a/x", 1).size_kb("/a/y", 2).size_kb("/b/x", 3)
}

#[tokio::test]
async fn a_newer_scan_silences_the_older_one_which_never_reports_done() {
    let rig = rig(two_roots_nas(), two_roots_script());
    let gate_a = rig.session.gate_exec("'/a/");
    let older = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", "/a").await })
    };
    wait_for_blocked(&rig.session, 2, &older).await;

    assert_eq!(rig.scanner.scan("c1", "/b").await, Ok(()), "the newer scan runs to the end");
    gate_a.open();
    assert_eq!(older.await.unwrap(), Ok(()));

    let done = rig.events.on("size:done");
    assert_eq!(done.len(), 1, "only the newer scan reports done");
    assert_eq!(done[0].payload()["totalFolders"], json!(1));
    assert_eq!(rig.events.entries_of("/a").len(), 2, "the older scan's listing only: its sizes are dropped");
    assert_eq!(rig.events.final_entry("/b", "/b/x").unwrap()["sizeKb"], json!(3));
}

#[tokio::test]
async fn an_older_scan_finishing_does_not_unregister_the_newer_one() {
    let rig = rig(two_roots_nas(), two_roots_script());
    let gate_a = rig.session.gate_exec("'/a/");
    let gate_b = rig.session.gate_exec("'/b/");
    let older = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", "/a").await })
    };
    wait_for_blocked(&rig.session, 2, &older).await;
    let newer = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", "/b").await })
    };
    wait_for_blocked(&rig.session, 3, &newer).await;

    gate_a.open();
    assert_eq!(older.await.unwrap(), Ok(()));
    assert!(rig.scanner.is_scanning("c1"), "the newer scan is still registered");

    rig.scanner.cancel("c1");
    gate_b.open();
    assert_eq!(newer.await.unwrap(), Ok(()));
    assert_eq!(rig.events.on("size:done").len(), 0, "the cancel reached the newer scan");
    assert_eq!(rig.events.entries_of("/b").len(), 1, "its size was dropped");
    assert!(!rig.scanner.is_scanning("c1"));
}
