//! Acceptance tests for cancelling a backup and for a newer run superseding
//! the one in flight, mirroring `backup:cancel` and the per-run token of
//! `backup:run`.
//!
//! A cancel must act at once even when the connection has stalled: the gated
//! downloads below never make progress and are never released, so only an
//! interrupt can end the run.

mod engine_support;
mod remote_common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use engine_support::*;
use remote_common::FakeNas;
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use winraid_lib::backup::engine::BackupEngine;
use winraid_lib::backup::plan::{BackupOutcome, BackupStats, FileStatus};

const MTIME: u64 = 1_700_000_000;

struct Rig {
    nas: Arc<FakeNas>,
    progress: Arc<Progress>,
    logs: Arc<Logs>,
    engine: Arc<BackupEngine<NasConnector>>,
    _home: tempfile::TempDir,
    dest: PathBuf,
}

fn rig(nas: Arc<FakeNas>) -> Rig {
    let home = tempfile::tempdir().expect("temp home");
    let dest = home.path().join("Backups");
    let (progress, logs) = (Progress::new(), Logs::new());
    let connector = NasConnector::new(nas.clone());
    let engine = Arc::new(BackupEngine::new(connector, progress.sink(), home.path().to_path_buf(), logs.log_fn()));
    Rig { nas, progress, logs, engine, _home: home, dest }
}

impl Rig {
    fn config(&self, sources: &[&str]) -> Value {
        json!({ "sources": sources, "localDest": self.dest.to_string_lossy(), "connectionId": "c1" })
    }

    fn start(&self, sources: &[&str]) -> JoinHandle<BackupOutcome> {
        let engine = self.engine.clone();
        let config = self.config(sources);
        tokio::spawn(async move { engine.run(&config).await })
    }

    fn downloads(&self) -> usize {
        self.nas.calls_of("download").len()
    }

    /// Waits until `count` downloads have been requested, while `run` goes on.
    async fn reached(&self, run: &JoinHandle<BackupOutcome>, count: usize) {
        wait_until_running(run, || self.downloads() >= count).await;
    }
}

/// Waits for a spawned run, failing the test when it has not ended in time.
async fn finished(handle: JoinHandle<BackupOutcome>) -> BackupStats {
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("the run ends promptly instead of waiting on the stalled download")
        .expect("run task");
    match outcome {
        BackupOutcome::Finished(stats) => stats,
        BackupOutcome::Refused(reason) => panic!("run refused: {reason}"),
    }
}

/// A source with two big files; the first is held after its first quarter,
/// as a network that has stopped delivering.
fn stalled_nas() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.file_with("/src/Big/first.bin", vec![1u8; 4000], MTIME);
    nas.file_with("/src/Big/second.bin", vec![2u8; 4000], MTIME);
    nas.file_with("/src/More/other.bin", vec![3u8; 100], MTIME);
    nas.gate_download("/src/Big/first.bin");
    nas
}

#[tokio::test]
async fn cancel_interrupts_a_download_that_has_stalled_and_removes_its_partial_file() {
    let rig = rig(stalled_nas());
    let run = rig.start(&["/src/Big"]);
    rig.reached(&run, 1).await;

    rig.engine.cancel();
    let stats = finished(run).await;

    assert_eq!(stats.files, 0);
    assert_eq!(stats.errors.len(), 1);
    assert_eq!(stats.errors[0].file.as_deref(), Some("Big/first.bin"));
    assert!(!rig.dest.join("Big").join("first.bin").exists(), "the half-written file is removed");
    assert_eq!(rig.downloads(), 1, "the run does not go on to the next file");
    let events = rig.progress.files();
    assert_eq!((events[0].file.as_deref(), events[0].status), (Some("Big/first.bin"), Some(FileStatus::Error)));
}

#[tokio::test]
async fn a_cancelled_run_still_closes_with_its_stats_and_returns_ok() {
    let rig = rig(stalled_nas());
    let run = rig.start(&["/src/Big"]);
    rig.reached(&run, 1).await;
    rig.engine.cancel();
    let stats = finished(run).await;

    let all = rig.progress.all();
    let last = all.last().unwrap();
    assert_eq!((last.file.clone(), last.status), (None, None));
    assert_eq!(last.stats, stats);
    assert!(rig.logs.any_containing("warn", &["Backup cancelled"]), "{:?}", rig.logs.all());
}

#[tokio::test]
async fn cancel_stops_before_the_next_source_is_even_listed() {
    let rig = rig(stalled_nas());
    let run = rig.start(&["/src/Big", "/src/More"]);
    rig.reached(&run, 1).await;
    rig.engine.cancel();
    finished(run).await;
    assert!(
        !rig.nas.calls_of("readdir").iter().any(|call| call.contains("/src/More")),
        "the second source is never walked: {:?}",
        rig.nas.calls_of("readdir")
    );
    assert!(!rig.dest.join("More").exists());
}

#[tokio::test]
async fn files_downloaded_before_the_cancel_are_kept() {
    let nas = FakeNas::new();
    nas.file_with("/src/Big/a.bin", vec![1u8; 100], MTIME);
    nas.file_with("/src/Big/b.bin", vec![2u8; 4000], MTIME);
    nas.gate_download("/src/Big/b.bin");
    let rig = rig(nas);
    let run = rig.start(&["/src/Big"]);
    rig.reached(&run, 2).await;
    rig.engine.cancel();
    let stats = finished(run).await;
    assert_eq!((stats.files, stats.bytes), (1, 100));
    assert_eq!(fs::read(rig.dest.join("Big").join("a.bin")).unwrap(), vec![1u8; 100]);
    assert!(!rig.dest.join("Big").join("b.bin").exists());
}

#[tokio::test]
async fn cancelling_when_nothing_runs_does_nothing_and_does_not_poison_the_next_run() {
    let nas = FakeNas::new();
    nas.file_with("/src/Docs/a.txt", b"hello", MTIME);
    let rig = rig(nas);
    rig.engine.cancel();
    let stats = finished(rig.start(&["/src/Docs"])).await;
    assert_eq!((stats.files, stats.errors.len()), (1, 0));
    rig.engine.cancel();
    let again = finished(rig.start(&["/src/Docs"])).await;
    assert_eq!((again.files, again.skipped), (0, 1));
}

#[tokio::test]
async fn a_run_after_a_cancelled_one_completes_normally() {
    let rig = rig(stalled_nas());
    let run = rig.start(&["/src/Big"]);
    rig.reached(&run, 1).await;
    rig.engine.cancel();
    finished(run).await;
    let stats = finished(rig.start(&["/src/More"])).await;
    assert_eq!((stats.files, stats.errors.len()), (1, 0));
    assert!(rig.dest.join("More").join("other.bin").exists());
}

// ---- a newer run supersedes the older one ----

fn two_stalled_sources() -> Arc<FakeNas> {
    let nas = FakeNas::new();
    nas.file_with("/src/A/big.bin", vec![1u8; 4000], MTIME);
    nas.file_with("/src/B/big.bin", vec![2u8; 4000], MTIME);
    nas.gate_download("/src/A/big.bin");
    nas.gate_download("/src/B/big.bin");
    nas
}

#[tokio::test]
async fn starting_a_run_cancels_the_one_in_flight() {
    let rig = rig(two_stalled_sources());
    let older = rig.start(&["/src/A"]);
    rig.reached(&older, 1).await;
    let newer = rig.start(&["/src/B"]);

    let older_stats = finished(older).await;
    assert_eq!(older_stats.files, 0);
    assert_eq!(older_stats.errors.len(), 1, "the superseded run ends with its interrupted file as an error");
    assert!(!rig.dest.join("A").join("big.bin").exists());

    rig.reached(&newer, 2).await;
    rig.engine.cancel();
    finished(newer).await;
}

#[tokio::test]
async fn an_older_run_ending_does_not_take_the_newer_runs_cancel_with_it() {
    let rig = rig(two_stalled_sources());
    let older = rig.start(&["/src/A"]);
    rig.reached(&older, 1).await;
    let newer = rig.start(&["/src/B"]);
    finished(older).await;
    rig.reached(&newer, 2).await;

    rig.engine.cancel();
    let newer_stats = finished(newer).await;
    assert_eq!(newer_stats.files, 0, "the cancel reached the newer run");
    assert_eq!(newer_stats.errors.len(), 1);
    assert!(!rig.dest.join("B").join("big.bin").exists());
}
