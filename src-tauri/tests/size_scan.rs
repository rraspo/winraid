//! Acceptance tests for the size scanner: the level it lists, the folders it
//! sizes (`du -x`, mount points not walked, `diskus` when present), the
//! events it streams, the per-connection limiter, the detection caches and
//! the on-demand drill. Mirrors `_scanSizeLevel` and the `remote:size-scan`
//! and `remote:size-scan-subtree` handlers of `electron/main.js` and
//! `electron/sizeScanner.test.js`. The failure and cancel paths are in
//! `size_scan_failures.rs`.

mod engine_support;
mod remote_common;

use std::sync::Arc;
use std::time::Duration;

use engine_support::*;
use remote_common::FakeNas;
use serde_json::{json, Value};
use winraid_lib::size::scan::{SizeEvent, SizeScanner};

const ROOT: &str = "/mnt/data";

fn data_nas() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.dir("/mnt/data/Docs").dir("/mnt/data/Photos").dir("/mnt/data/Movies");
    nas.file("/mnt/data/notes.txt", vec![0u8; 2048]);
    nas.dir("/mnt/data/.git").dir("/mnt/data/@eaDir").dir("/mnt/data/#recycle").dir("/mnt/data/.@__thumb");
    nas
}

fn data_script() -> ExecScript {
    ExecScript::new()
        .size_kb("/mnt/data/Docs", 512)
        .size_kb("/mnt/data/Photos", 5120)
        .size_kb("/mnt/data/Movies", 40960)
}

struct Rig {
    nas: Arc<FakeNas>,
    session: Arc<ScriptedSession>,
    provider: Arc<FixedProvider>,
    events: Arc<Events>,
    logs: Arc<Logs>,
    scanner: Arc<SizeScanner<FixedProvider>>,
}

fn rig(nas: Arc<FakeNas>, script: ExecScript) -> Rig {
    script.install(&nas);
    let session = ScriptedSession::new(nas.clone());
    let provider = FixedProvider::with("c1", session.clone());
    let events = Events::new();
    let logs = Logs::new();
    let scanner = scanner_for(&provider, &events, &logs);
    Rig { nas, session, provider, events, logs, scanner }
}

fn paths_of(entries: &[Value]) -> Vec<String> {
    entries.iter().map(|entry| entry["path"].as_str().unwrap().to_string()).collect()
}

fn du_commands(nas: &FakeNas) -> Vec<String> {
    nas.commands().into_iter().filter(|command| command.starts_with("du ")).collect()
}

// ---- one level, streamed ----

#[tokio::test]
async fn lists_the_children_first_then_sizes_each_folder_and_finishes() {
    let rig = rig(data_nas(), data_script());
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));

    let levels = rig.events.on("size:level");
    let SizeEvent::Level { connection_id, parent_path, entries } = &levels[0] else { panic!("level first") };
    assert_eq!((connection_id.as_str(), parent_path.as_str()), ("c1", ROOT));
    let first: Vec<Value> = entries.iter().map(|entry| serde_json::to_value(entry).unwrap()).collect();
    assert_eq!(
        first,
        [
            json!({ "name": "Docs", "path": "/mnt/data/Docs", "type": "dir", "sizeKb": 0 }),
            json!({ "name": "Photos", "path": "/mnt/data/Photos", "type": "dir", "sizeKb": 0 }),
            json!({ "name": "Movies", "path": "/mnt/data/Movies", "type": "dir", "sizeKb": 0 }),
            json!({ "name": "notes.txt", "path": "/mnt/data/notes.txt", "type": "file", "sizeKb": 2 }),
        ]
    );

    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap(), json!({ "name": "Docs", "path": "/mnt/data/Docs", "type": "dir", "sizeKb": 512 }));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Photos").unwrap()["sizeKb"], json!(5120));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Movies").unwrap()["sizeKb"], json!(40960));

    let all = rig.events.all();
    assert!(matches!(all.first(), Some(SizeEvent::Level { .. })), "the listing is the first event");
    let done = rig.events.on("size:done");
    assert_eq!(done.len(), 1);
    assert!(matches!(all.last(), Some(SizeEvent::Done { .. })), "done is the last event");
    let SizeEvent::Done { connection_id, total_folders, .. } = &done[0] else { unreachable!() };
    assert_eq!((connection_id.as_str(), *total_folders), ("c1", 4));
}

#[tokio::test]
async fn each_folder_is_emitted_as_its_own_single_entry_level() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let levels = rig.events.on("size:level");
    assert_eq!(levels.len(), 4, "the listing and one per folder");
    for event in &levels[1..] {
        let SizeEvent::Level { parent_path, entries, .. } = event else { unreachable!() };
        assert_eq!((parent_path.as_str(), entries.len()), (ROOT, 1));
    }
}

#[tokio::test]
async fn progress_follows_the_listing_and_each_sized_folder() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let progress: Vec<(String, usize)> = rig
        .events
        .on("size:progress")
        .into_iter()
        .map(|event| match event {
            SizeEvent::Progress { connection_id, path, count, .. } => {
                assert_eq!(connection_id, "c1");
                (path, count)
            }
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(progress[0], (ROOT.to_string(), 4), "the listing is reported first");
    let mut folders: Vec<String> = progress[1..].iter().map(|(path, count)| {
        assert_eq!(*count, 4);
        path.clone()
    }).collect();
    folders.sort();
    assert_eq!(folders, ["/mnt/data/Docs", "/mnt/data/Movies", "/mnt/data/Photos"]);
}

#[tokio::test]
async fn nas_metadata_and_hidden_folders_are_neither_listed_nor_sized() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let paths = paths_of(&rig.events.entries_of(ROOT));
    for hidden in [".git", "@eaDir", "#recycle", ".@__thumb"] {
        assert!(!paths.iter().any(|path| path.ends_with(hidden)), "{hidden} is skipped");
    }
    assert!(rig.nas.commands().iter().all(|command| !command.contains("@eaDir") && !command.contains(".git")));
}

#[tokio::test]
async fn files_are_sized_from_the_listing_without_a_command() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert!(du_commands(&rig.nas).iter().all(|command| !command.contains("notes.txt")));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/notes.txt").unwrap()["sizeKb"], json!(2));
}

#[tokio::test]
async fn an_empty_folder_finishes_with_no_commands() {
    let nas = FakeNas::new();
    nas.dir("/mnt/data");
    let rig = rig(nas, ExecScript::new());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.events.entries_of(ROOT).len(), 0);
    assert!(du_commands(&rig.nas).is_empty());
    let SizeEvent::Done { total_folders, .. } = rig.events.on("size:done")[0].clone() else { unreachable!() };
    assert_eq!(total_folders, 0);
}

#[tokio::test]
async fn a_folder_of_only_files_runs_no_size_command() {
    let nas = FakeNas::new();
    nas.file("/mnt/data/a.bin", vec![0u8; 1024]).file("/mnt/data/b.bin", vec![0u8; 3072]);
    let rig = rig(nas, ExecScript::new());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert!(du_commands(&rig.nas).is_empty());
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn the_root_folder_scans_with_slash_separated_paths() {
    let nas = FakeNas::new();
    nas.dir("/home").dir("/mnt");
    let rig = rig(nas, ExecScript::new().size_kb("/home", 10).size_kb("/mnt", 20));
    rig.scanner.scan("c1", "/").await.unwrap();
    assert_eq!(paths_of(&rig.events.entries_of("/"))[..2], ["/home", "/mnt"]);
    assert_eq!(rig.events.final_entry("/", "/mnt").unwrap()["sizeKb"], json!(20));
}

#[tokio::test]
async fn a_zero_kilobyte_folder_is_a_real_size_not_a_failure() {
    let rig = rig(data_nas(), data_script().size_kb("/mnt/data/Docs", 0));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(
        rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap(),
        json!({ "name": "Docs", "path": "/mnt/data/Docs", "type": "dir", "sizeKb": 0 })
    );
}

// ---- du -x and mounts ----

#[tokio::test]
async fn folders_are_sized_with_du_that_stays_on_one_filesystem() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let mut commands = du_commands(&rig.nas);
    commands.sort();
    assert_eq!(
        commands,
        ["du -skx '/mnt/data/Docs'", "du -skx '/mnt/data/Movies'", "du -skx '/mnt/data/Photos'"]
    );
}

#[tokio::test]
async fn a_folder_that_is_another_filesystems_mount_point_is_flagged_and_never_walked() {
    let rig = rig(data_nas(), data_script().mounts(&["/", "/mnt/data/Movies"]));
    rig.scanner.scan("c1", ROOT).await.unwrap();

    let listed = rig.events.entries_of(ROOT);
    let movies = listed.iter().find(|entry| entry["path"] == "/mnt/data/Movies").unwrap();
    assert_eq!(*movies, json!({ "name": "Movies", "path": "/mnt/data/Movies", "type": "dir", "sizeKb": 0, "status": "mount" }));
    assert!(rig.nas.commands().iter().all(|command| !command.contains("Movies")), "no command touches the mount");
    assert_eq!(
        listed.iter().filter(|entry| entry["path"] == "/mnt/data/Movies").count(),
        1,
        "the mount is reported once and never updated"
    );
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
    let SizeEvent::Done { total_folders, .. } = rig.events.on("size:done")[0].clone() else { unreachable!() };
    assert_eq!(total_folders, 4, "the mount still counts as a folder of the level");
}

#[tokio::test]
async fn a_mount_point_can_be_drilled_into_and_sized_on_its_own() {
    let nas = data_nas();
    nas.dir("/mnt/data/Movies/2024").dir("/mnt/data/Movies/2025");
    let script = data_script().mounts(&["/", "/mnt/data/Movies"]).size_kb("/mnt/data/Movies/2024", 100).size_kb("/mnt/data/Movies/2025", 200);
    let rig = rig(nas, script);
    assert_eq!(rig.scanner.scan_subtree("c1", "/mnt/data/Movies").await, Ok(()));
    assert_eq!(rig.events.final_entry("/mnt/data/Movies", "/mnt/data/Movies/2024").unwrap()["sizeKb"], json!(100));
    assert_eq!(rig.events.final_entry("/mnt/data/Movies", "/mnt/data/Movies/2025").unwrap()["sizeKb"], json!(200));
}

#[tokio::test]
async fn the_mount_table_is_read_once_per_scan() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.session.count_commands("cat /proc/mounts"), 1);
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.session.count_commands("cat /proc/mounts"), 2);
}

#[tokio::test]
async fn a_remote_without_a_mount_table_is_still_scanned_with_du_x() {
    let rig = rig(data_nas(), data_script().no_mount_table());
    assert_eq!(rig.scanner.scan("c1", ROOT).await, Ok(()));
    assert_eq!(du_commands(&rig.nas).len(), 3);
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
    assert!(rig.events.entries_of(ROOT).iter().all(|entry| entry.get("status").is_none()));
}

// ---- the sizing tool ----

#[tokio::test]
async fn diskus_is_used_when_the_remote_has_it() {
    let rig = rig(data_nas(), data_script().tools(&["diskus", "du"]));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let mut commands: Vec<String> = rig.nas.commands().into_iter().filter(|command| command.contains("diskus -b")).collect();
    commands.sort();
    assert_eq!(
        commands,
        ["diskus -b '/mnt/data/Docs'", "diskus -b '/mnt/data/Movies'", "diskus -b '/mnt/data/Photos'"]
    );
    assert!(du_commands(&rig.nas).is_empty());
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Photos").unwrap()["sizeKb"], json!(5120));
}

#[tokio::test]
async fn diskus_gives_way_to_du_x_below_a_filesystem_boundary() {
    let nas = FakeNas::new();
    nas.dir("/home").dir("/mnt").dir("/mnt/nas");
    let script = ExecScript::new().tools(&["diskus", "du"]).mounts(&["/", "/mnt/nas"]).size_kb("/home", 10).size_kb("/mnt", 20);
    let rig = rig(nas, script);
    rig.scanner.scan("c1", "/").await.unwrap();
    let commands = rig.nas.commands();
    assert!(commands.contains(&"diskus -b '/home'".to_string()), "no mount below /home: {commands:?}");
    assert!(commands.contains(&"du -skx '/mnt'".to_string()), "a mount below /mnt forces du -x: {commands:?}");
    assert!(!commands.contains(&"diskus -b '/mnt'".to_string()));
    assert_eq!(rig.events.final_entry("/", "/mnt").unwrap()["sizeKb"], json!(20));
}

#[tokio::test]
async fn unparseable_diskus_output_is_redone_with_du() {
    let script = data_script()
        .tools(&["diskus", "du"])
        .diskus_reply("/mnt/data/Docs", remote_common::ran("1.85 GB (1985 bytes)\n"));
    let rig = rig(data_nas(), script);
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let commands = rig.nas.commands();
    assert!(commands.contains(&"diskus -b '/mnt/data/Docs'".to_string()));
    assert!(commands.contains(&"du -skx '/mnt/data/Docs'".to_string()), "falls back to du: {commands:?}");
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
}

#[tokio::test]
async fn a_diskus_that_fails_to_run_is_redone_with_du() {
    let script = data_script()
        .tools(&["diskus", "du"])
        .diskus_reply("/mnt/data/Docs", remote_common::exited(127, "diskus: not found"));
    let rig = rig(data_nas(), script);
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let entry = rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap();
    assert_eq!(entry["sizeKb"], json!(512));
    assert!(entry.get("status").is_none());
}

#[tokio::test]
async fn the_tool_is_probed_once_per_connection() {
    let rig = rig(data_nas(), data_script().tools(&["diskus", "du"]));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    rig.scanner.scan("c1", ROOT).await.unwrap();
    rig.scanner.scan_subtree("c1", ROOT).await.unwrap();
    assert_eq!(rig.session.count_commands("command -v"), 1);
}

#[tokio::test]
async fn a_failed_probe_means_du_and_is_not_retried() {
    let probe_failure = remote_common::exited(2, "probe failed");
    let rig = rig(data_nas(), data_script().tools(&["diskus", "du"]).probe_reply(probe_failure));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.session.count_commands("command -v"), 1);
    assert!(rig.nas.commands().iter().all(|command| !command.starts_with("diskus")));
    assert_eq!(rig.events.final_entry(ROOT, "/mnt/data/Docs").unwrap()["sizeKb"], json!(512));
}

#[tokio::test]
async fn each_connection_detects_its_own_tool() {
    let first = rig(data_nas(), data_script().tools(&["diskus", "du"]));
    let second_nas = data_nas();
    data_script().install(&second_nas);
    let second_session = ScriptedSession::new(second_nas.clone());
    first.provider.add("c2", second_session.clone());
    first.scanner.scan("c1", ROOT).await.unwrap();
    first.scanner.scan("c2", ROOT).await.unwrap();
    assert!(first.nas.commands().iter().any(|command| command.starts_with("diskus -b")));
    assert!(second_nas.commands().iter().all(|command| !command.starts_with("diskus")));
    assert_eq!(second_session.count_commands("command -v"), 1);
}

// ---- the drill ----

#[tokio::test]
async fn a_drill_emits_only_levels_and_no_progress_done_or_error() {
    let nas = data_nas();
    nas.dir("/mnt/data/Docs/Invoices").dir("/mnt/data/Docs/Letters").file("/mnt/data/Docs/readme.txt", vec![0u8; 1024]);
    let script = data_script().size_kb("/mnt/data/Docs/Invoices", 30).size_kb("/mnt/data/Docs/Letters", 40);
    let rig = rig(nas, script);
    assert_eq!(rig.scanner.scan_subtree("c1", "/mnt/data/Docs").await, Ok(()));

    assert_eq!(rig.events.on("size:progress").len(), 0);
    assert_eq!(rig.events.on("size:done").len(), 0);
    assert_eq!(rig.events.on("size:error").len(), 0);
    let first = rig.events.entries_of("/mnt/data/Docs");
    assert_eq!(first.len(), 5, "three listed children and two sized folders");
    assert_eq!(rig.events.final_entry("/mnt/data/Docs", "/mnt/data/Docs/Invoices").unwrap()["sizeKb"], json!(30));
    assert_eq!(rig.events.final_entry("/mnt/data/Docs", "/mnt/data/Docs/readme.txt").unwrap()["sizeKb"], json!(1));
}

#[tokio::test]
async fn a_drill_does_not_register_as_a_scan() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan_subtree("c1", ROOT).await.unwrap();
    assert!(!rig.scanner.is_scanning("c1"));
}

#[tokio::test]
async fn a_scan_is_registered_only_while_it_runs() {
    let rig = rig(data_nas(), data_script());
    let gate = rig.session.gate_exec("du -skx");
    let running = {
        let scanner = rig.scanner.clone();
        tokio::spawn(async move { scanner.scan("c1", ROOT).await })
    };
    wait_for_blocked(&rig.session, 1, &running).await;
    assert!(rig.scanner.is_scanning("c1"));
    gate.open();
    running.await.unwrap().unwrap();
    assert!(!rig.scanner.is_scanning("c1"));
}

// ---- liveness ----

#[tokio::test]
async fn a_running_scan_keeps_the_connection_alive_and_the_renderer_informed() {
    let rig = rig(data_nas(), data_script());
    rig.session.delay_exec(Duration::from_millis(300));
    let options = winraid_lib::size::scan::ScanOptions {
        heartbeat_interval: Duration::from_millis(20),
        ..quick_options()
    };
    let scanner = scanner_with(&rig.provider, &rig.events, &rig.logs, options);
    scanner.scan("c1", ROOT).await.unwrap();

    let progress = rig.events.on("size:progress");
    assert!(progress.len() >= 8, "heartbeats arrive while folders are sized: {}", progress.len());
    for event in &progress {
        let SizeEvent::Progress { connection_id, count, .. } = event else { unreachable!() };
        assert_eq!((connection_id.as_str(), *count), ("c1", 4));
    }
    assert!(rig.provider.touched().len() >= 8,"the pooled session is touched on every beat");

    let settled = rig.events.len();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.events.len(), settled, "nothing is emitted once the scan has returned");
}

#[tokio::test]
async fn every_sizing_touches_the_pooled_session() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    let touches = rig.provider.touched();
    assert!(touches.len() >= 3);
    assert!(touches.iter().all(|id| id == "c1"));
}

// ---- the per-connection limiter ----

fn many_dirs_nas(root: &str, count: usize) -> (Arc<FakeNas>, ExecScript) {
    let nas = FakeNas::new();
    let mut script = ExecScript::new();
    for index in 0..count {
        let path = format!("{root}/d{index:02}");
        nas.dir(&path);
        script = script.size_kb(&path, index as u64 + 1);
    }
    (nas, script)
}

#[tokio::test]
async fn at_most_four_size_commands_run_at_once_on_a_connection() {
    let (nas, script) = many_dirs_nas(ROOT, 12);
    let rig = rig(nas, script);
    rig.session.delay_exec(Duration::from_millis(40));
    rig.scanner.scan("c1", ROOT).await.unwrap();
    assert_eq!(rig.session.peak_exec(), 4, "four in parallel, never more");
    assert_eq!(du_commands(&rig.nas).len(), 12);
    assert_eq!(rig.events.on("size:done").len(), 1);
}

#[tokio::test]
async fn overlapping_scans_and_drills_on_one_connection_share_the_four_slots() {
    let nas = FakeNas::new();
    let mut script = ExecScript::new();
    for root in ["/a", "/b"] {
        for index in 0..8 {
            let path = format!("{root}/d{index}");
            nas.dir(&path);
            script = script.size_kb(&path, 1);
        }
    }
    let rig = rig(nas, script);
    rig.session.delay_exec(Duration::from_millis(40));
    let (scan, drill) = tokio::join!(rig.scanner.scan("c1", "/a"), rig.scanner.scan_subtree("c1", "/b"));
    assert_eq!((scan, drill), (Ok(()), Ok(())));
    assert_eq!(du_commands(&rig.nas).len(), 16);
    assert_eq!(rig.session.peak_exec(), 4, "one limiter per connection, shared by every scan on it");
}

#[tokio::test]
async fn connections_do_not_share_a_limiter() {
    let (first_nas, first_script) = many_dirs_nas(ROOT, 8);
    let (second_nas, second_script) = many_dirs_nas(ROOT, 8);
    first_script.install(&first_nas);
    second_script.install(&second_nas);
    let first_session = ScriptedSession::new(first_nas.clone());
    let second_session = ScriptedSession::new(second_nas.clone());
    first_session.delay_exec(Duration::from_millis(40));
    second_session.delay_exec(Duration::from_millis(40));
    let provider = FixedProvider::with("c1", first_session.clone());
    provider.add("c2", second_session.clone());
    let events = Events::new();
    let logs = Logs::new();
    let scanner = scanner_for(&provider, &events, &logs);
    let (first, second) = tokio::join!(scanner.scan("c1", ROOT), scanner.scan("c2", ROOT));
    assert_eq!((first, second), (Ok(()), Ok(())));
    assert_eq!(first_session.peak_exec(), 4);
    assert_eq!(second_session.peak_exec(), 4, "the second connection is not held back by the first");
}

#[tokio::test]
async fn events_name_the_connection_they_belong_to() {
    let rig = rig(data_nas(), data_script());
    rig.scanner.scan("c1", ROOT).await.unwrap();
    for event in rig.events.all() {
        let payload = event.payload();
        assert_eq!(payload["connectionId"], json!("c1"), "{}", event.channel());
    }
}
