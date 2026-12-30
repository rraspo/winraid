//! Acceptance tests for finding and downloading the local ffmpeg, mirroring
//! `electron/ffmpeg-local.test.js` and `ffmpeg-local.chain.test.js`: candidate
//! order, the fall-through chain, cancel, progress and cleanup. Downloads,
//! unzipping and the version probe are faked; no network, no real ffmpeg.


use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde_json::json;
use winraid_lib::media::discovery::*;
use winraid_lib::media::ffmpeg::{FfmpegCandidate, FfmpegProbe, FFMPEG_PINNED_VERSION};

fn available(version: &str) -> FfmpegProbe {
    FfmpegProbe { available: true, version: Some(version.to_string()) }
}

fn unavailable() -> FfmpegProbe {
    FfmpegProbe { available: false, version: None }
}

// ---------------------------------------------------------------------------
// Candidates and lookup
// ---------------------------------------------------------------------------

#[test]
fn the_downloaded_copy_lives_in_an_ffmpeg_folder_of_the_data_dir() {
    let path = downloaded_ffmpeg_path(Path::new("/data"));
    assert_eq!(path, Path::new("/data").join("ffmpeg").join("ffmpeg.exe"));
}

#[test]
fn the_candidates_run_custom_then_downloaded_then_path() {
    let found = candidates(Path::new("/data"), Some("D:/tools/ffmpeg.exe"));
    assert_eq!(found.len(), 3);
    assert_eq!(found[0], Candidate { path: "D:/tools/ffmpeg.exe".into(), source: FfmpegSource::Custom });
    assert_eq!(found[1].source, FfmpegSource::Downloaded);
    assert_eq!(PathBuf::from(&found[1].path), downloaded_ffmpeg_path(Path::new("/data")));
    assert_eq!(found[2], Candidate { path: "ffmpeg".into(), source: FfmpegSource::Path });
}

#[test]
fn an_absent_or_empty_custom_path_is_not_a_candidate() {
    for custom in [None, Some(""), Some("   ")] {
        let found = candidates(Path::new("/data"), custom);
        assert_eq!(found.iter().map(|candidate| candidate.source).collect::<Vec<_>>(), [FfmpegSource::Downloaded, FfmpegSource::Path], "{custom:?}");
    }
}

#[test]
fn the_sources_are_named_the_way_the_renderer_reads_them() {
    assert_eq!(FfmpegSource::Custom.as_str(), "custom");
    assert_eq!(FfmpegSource::Downloaded.as_str(), "downloaded");
    assert_eq!(FfmpegSource::Path.as_str(), "path");
}

/// Answers a probe per path and records the order they were asked in.
struct Probes {
    working: Vec<(String, FfmpegProbe)>,
    asked: Mutex<Vec<String>>,
}

impl Probes {
    fn new(working: &[(&str, FfmpegProbe)]) -> Probes {
        Probes { working: working.iter().map(|(path, probe)| (path.to_string(), probe.clone())).collect(), asked: Mutex::new(Vec::new()) }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl BinaryProbe for Probes {
    async fn probe(&self, path: &str) -> FfmpegProbe {
        self.asked.lock().unwrap().push(path.to_string());
        self.working.iter().find(|(known, _)| known == path).map(|(_, probe)| probe.clone()).unwrap_or_else(unavailable)
    }
}

fn downloaded() -> String {
    downloaded_ffmpeg_path(Path::new("/data")).to_string_lossy().into_owned()
}

#[tokio::test]
async fn the_located_ffmpeg_wins_over_the_downloaded_one() {
    let probes = Probes::new(&[("D:/tools/ffmpeg.exe", available("7.0")), (&downloaded(), available("8.1.2")), ("ffmpeg", available("6.0"))]);
    let found = find_local_ffmpeg(Path::new("/data"), Some("D:/tools/ffmpeg.exe"), &probes, &|_| true).await;
    assert_eq!(found, Some(LocalFfmpeg { path: "D:/tools/ffmpeg.exe".into(), source: FfmpegSource::Custom, version: Some("7.0".into()) }));
}

#[tokio::test]
async fn a_located_ffmpeg_that_does_not_run_is_skipped() {
    let probes = Probes::new(&[(&downloaded(), available("8.1.2"))]);
    let found = find_local_ffmpeg(Path::new("/data"), Some("D:/gone/ffmpeg.exe"), &probes, &|_| true).await.unwrap();
    assert_eq!(found.source, FfmpegSource::Downloaded);
    assert_eq!(found.version.as_deref(), Some("8.1.2"));
}

#[tokio::test]
async fn the_downloaded_copy_is_not_probed_when_the_file_is_missing() {
    let probes = Probes::new(&[("ffmpeg", available("6.0"))]);
    let found = find_local_ffmpeg(Path::new("/data"), None, &probes, &|_| false).await.unwrap();
    assert_eq!(found.source, FfmpegSource::Path);
    assert_eq!(found.path, "ffmpeg");
    assert_eq!(probes.asked(), ["ffmpeg"]);
}

#[tokio::test]
async fn the_custom_and_path_candidates_are_probed_without_checking_the_disk() {
    let probes = Probes::new(&[]);
    let found = find_local_ffmpeg(Path::new("/data"), Some("D:/x/ffmpeg.exe"), &probes, &|_| false).await;
    assert_eq!(found, None);
    assert_eq!(probes.asked(), ["D:/x/ffmpeg.exe", "ffmpeg"]);
}

#[tokio::test]
async fn nothing_found_is_none() {
    let probes = Probes::new(&[]);
    assert_eq!(find_local_ffmpeg(Path::new("/data"), None, &probes, &|_| true).await, None);
}

// ---------------------------------------------------------------------------
// The download chain
// ---------------------------------------------------------------------------

/// What one URL does when fetched.
#[derive(Clone)]
enum Fetch {
    Succeeds { chunks: Vec<f64> },
    Http(u16),
    CancelsMidway,
}

struct Network {
    script: Vec<(String, Fetch)>,
    requested: Mutex<Vec<String>>,
}

impl Network {
    fn new(script: &[(&str, Fetch)]) -> Network {
        Network { script: script.iter().map(|(url, fetch)| (url.to_string(), fetch.clone())).collect(), requested: Mutex::new(Vec::new()) }
    }

    fn requested(&self) -> Vec<String> {
        self.requested.lock().unwrap().clone()
    }
}

impl Downloader for Network {
    async fn fetch(&self, url: &str, destination: &Path, on_progress: &mut (dyn FnMut(f64) + Send), cancel: &AtomicBool) -> Result<(), FetchError> {
        self.requested.lock().unwrap().push(url.to_string());
        let fetch = self.script.iter().find(|(known, _)| known == url).map(|(_, fetch)| fetch.clone()).unwrap_or(Fetch::Http(404));
        match fetch {
            Fetch::Http(status) => Err(FetchError::Failed(format!("Download failed (HTTP {status})"))),
            Fetch::CancelsMidway => {
                std::fs::write(destination, b"partial").unwrap();
                on_progress(0.4);
                cancel.store(true, Ordering::SeqCst);
                Err(FetchError::Canceled)
            }
            Fetch::Succeeds { chunks } => {
                std::fs::write(destination, b"zip").unwrap();
                for fraction in chunks {
                    on_progress(fraction);
                }
                Ok(())
            }
        }
    }
}

/// Unpacks into `<destination>/<build>/bin/ffmpeg.exe`, or fails, or unpacks
/// an archive with no binary in it.
struct Unzip {
    outcome: Result<bool, String>,
    extracted: Mutex<usize>,
}

impl Unzip {
    fn with_binary() -> Unzip {
        Unzip { outcome: Ok(true), extracted: Mutex::new(0) }
    }

    fn without_binary() -> Unzip {
        Unzip { outcome: Ok(false), extracted: Mutex::new(0) }
    }

    fn failing() -> Unzip {
        Unzip { outcome: Err("Could not extract the ffmpeg archive".into()), extracted: Mutex::new(0) }
    }
}

impl Extractor for Unzip {
    async fn extract(&self, _archive: &Path, destination: &Path) -> Result<(), String> {
        *self.extracted.lock().unwrap() += 1;
        match &self.outcome {
            Err(message) => Err(message.clone()),
            Ok(has_binary) => {
                let bin = destination.join("ffmpeg-build").join("bin");
                std::fs::create_dir_all(&bin).unwrap();
                if *has_binary {
                    std::fs::write(bin.join("ffmpeg.exe"), b"exe").unwrap();
                }
                Ok(())
            }
        }
    }
}

/// The SHA-256 of the bytes [`Network`] writes for a successful fetch.
const ZIP_SHA256: &str = "4a70fe9aa6436e02c2dea340fbd1e352e4ef2d8ce6ca52ad25d4b95471fc8bf2";

/// Three pinned sources, so the fall-through rules stay covered whatever the
/// shipped list holds.
const SOURCES: [FfmpegCandidate; 3] = [
    FfmpegCandidate { url: "https://example.test/first.zip", sha256: ZIP_SHA256 },
    FfmpegCandidate { url: "https://example.test/second.zip", sha256: ZIP_SHA256 },
    FfmpegCandidate { url: "https://example.test/third.zip", sha256: ZIP_SHA256 },
];

fn first_url() -> &'static str {
    SOURCES[0].url
}

fn leftovers(data_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(data_dir.join("ffmpeg")) {
        Ok(entries) => entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

async fn download(
    data_dir: &Path,
    network: &Network,
    unzip: &Unzip,
    probes: &Probes,
    cancel: &AtomicBool,
) -> (DownloadOutcome, Vec<f64>) {
    download_from(&SOURCES, data_dir, network, unzip, probes, cancel).await
}

async fn download_from(
    sources: &[FfmpegCandidate],
    data_dir: &Path,
    network: &Network,
    unzip: &Unzip,
    probes: &Probes,
    cancel: &AtomicBool,
) -> (DownloadOutcome, Vec<f64>) {
    let mut fractions = Vec::new();
    let outcome = {
        let mut on_progress = |fraction: f64| fractions.push(fraction);
        download_ffmpeg(sources, data_dir, network, unzip, probes, &mut on_progress, cancel).await
    };
    (outcome, fractions)
}

#[tokio::test]
async fn the_first_source_that_works_installs_the_binary_and_reports_its_version() {
    let data = tempfile::tempdir().unwrap();
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![0.25, 1.0] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available(FFMPEG_PINNED_VERSION))]);
    let (outcome, fractions) = download(data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;

    assert_eq!(
        outcome,
        DownloadOutcome::Done { path: downloaded_ffmpeg_path(data.path()), version: Some(FFMPEG_PINNED_VERSION.into()), source: first_url().into() }
    );
    assert_eq!(std::fs::read(downloaded_ffmpeg_path(data.path())).unwrap(), b"exe");
    assert_eq!(fractions, [0.25, 1.0]);
    assert_eq!(network.requested(), [first_url()]);
}

#[tokio::test]
async fn the_archive_and_the_extract_folder_are_removed_after_a_success() {
    let data = tempfile::tempdir().unwrap();
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    download(data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;
    assert_eq!(leftovers(data.path()), ["ffmpeg.exe"]);
}

#[tokio::test]
async fn a_source_answering_404_falls_through_to_the_next() {
    let data = tempfile::tempdir().unwrap();
    let second = SOURCES[1].url;
    let network = Network::new(&[(first_url(), Fetch::Http(404)), (second, Fetch::Succeeds { chunks: vec![1.0] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    let (outcome, _) = download(data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;

    assert!(matches!(&outcome, DownloadOutcome::Done { source, .. } if source == second), "{outcome:?}");
    assert_eq!(network.requested(), [first_url(), second]);
}

#[tokio::test]
async fn an_archive_that_will_not_unpack_falls_through() {
    let data = tempfile::tempdir().unwrap();
    let all = SOURCES.map(|source| (source.url, Fetch::Succeeds { chunks: vec![] }));
    let network = Network::new(&all);
    let (outcome, _) = download(data.path(), &network, &Unzip::failing(), &Probes::new(&[]), &AtomicBool::new(false)).await;

    assert!(matches!(outcome, DownloadOutcome::Failed(_)));
    assert_eq!(network.requested().len(), SOURCES.len());
}

#[tokio::test]
async fn an_archive_with_no_binary_in_it_falls_through() {
    let data = tempfile::tempdir().unwrap();
    let all = SOURCES.map(|source| (source.url, Fetch::Succeeds { chunks: vec![] }));
    let (outcome, _) = download(data.path(), &Network::new(&all), &Unzip::without_binary(), &Probes::new(&[]), &AtomicBool::new(false)).await;
    match outcome {
        DownloadOutcome::Failed(message) => assert!(message.contains("ffmpeg.exe not found in the downloaded archive"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_binary_that_does_not_run_falls_through() {
    let data = tempfile::tempdir().unwrap();
    let all = SOURCES.map(|source| (source.url, Fetch::Succeeds { chunks: vec![] }));
    let (outcome, _) = download(data.path(), &Network::new(&all), &Unzip::with_binary(), &Probes::new(&[]), &AtomicBool::new(false)).await;
    match outcome {
        DownloadOutcome::Failed(message) => assert!(message.contains("The downloaded ffmpeg did not run"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn every_source_failing_lists_each_one_with_its_reason() {
    let data = tempfile::tempdir().unwrap();
    let network = Network::new(&[]);
    let (outcome, _) = download(data.path(), &network, &Unzip::with_binary(), &Probes::new(&[]), &AtomicBool::new(false)).await;

    let DownloadOutcome::Failed(message) = outcome else { panic!("expected a failure") };
    let mut expected = String::from("Every ffmpeg download source failed:");
    for source in SOURCES {
        expected.push_str(&format!("\n{}: Download failed (HTTP 404)", source.url));
    }
    assert_eq!(message, expected);
}

#[tokio::test]
async fn a_failed_attempt_leaves_nothing_behind() {
    let data = tempfile::tempdir().unwrap();
    let all = SOURCES.map(|source| (source.url, Fetch::Succeeds { chunks: vec![] }));
    download(data.path(), &Network::new(&all), &Unzip::with_binary(), &Probes::new(&[]), &AtomicBool::new(false)).await;
    assert!(leftovers(data.path()).is_empty(), "{:?}", leftovers(data.path()));
}

#[tokio::test]
async fn a_cancel_during_a_download_stops_the_chain_and_cleans_up() {
    let data = tempfile::tempdir().unwrap();
    let network = Network::new(&[(first_url(), Fetch::CancelsMidway)]);
    let (outcome, fractions) = download(data.path(), &network, &Unzip::with_binary(), &Probes::new(&[]), &AtomicBool::new(false)).await;

    assert_eq!(outcome, DownloadOutcome::Canceled);
    assert_eq!(network.requested(), [first_url()], "no further source is tried");
    assert_eq!(fractions, [0.4]);
    assert!(leftovers(data.path()).is_empty(), "{:?}", leftovers(data.path()));
}

#[tokio::test]
async fn a_cancel_that_is_already_set_makes_no_request() {
    let data = tempfile::tempdir().unwrap();
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] })]);
    let cancel = AtomicBool::new(true);
    let (outcome, _) = download(data.path(), &network, &Unzip::with_binary(), &Probes::new(&[]), &cancel).await;
    assert_eq!(outcome, DownloadOutcome::Canceled);
    assert!(network.requested().is_empty());
}

#[tokio::test]
async fn progress_is_the_current_sources_and_does_not_carry_over() {
    let data = tempfile::tempdir().unwrap();
    // The first source delivers most of its bytes, then fails to unpack.
    let second = SOURCES[1].url;
    let network = Network::new(&[
        (first_url(), Fetch::Succeeds { chunks: vec![0.6, 0.9] }),
        (second, Fetch::Succeeds { chunks: vec![0.1, 1.0] }),
    ]);
    let unzip = Unzip::without_binary();
    let (_, fractions) = download(data.path(), &network, &unzip, &Probes::new(&[]), &AtomicBool::new(false)).await;
    // Each source restarts from its own first report.
    assert_eq!(&fractions[..2], [0.6, 0.9]);
    assert_eq!(&fractions[2..4], [0.1, 1.0]);
}

#[tokio::test]
async fn an_older_download_in_the_folder_is_replaced() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("ffmpeg")).unwrap();
    std::fs::write(downloaded_ffmpeg_path(data.path()), b"old build").unwrap();
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    download(data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;
    assert_eq!(std::fs::read(downloaded_ffmpeg_path(data.path())).unwrap(), b"exe");
}


#[tokio::test]
async fn an_archive_that_does_not_match_its_pin_is_refused_before_unpacking() {
    let data = tempfile::tempdir().unwrap();
    let tampered = [FfmpegCandidate { url: "https://example.test/first.zip", sha256: "0".repeat(64).leak() }];
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] })]);
    let unzip = Unzip::with_binary();
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    let (outcome, _) = download_from(&tampered, data.path(), &network, &unzip, &probes, &AtomicBool::new(false)).await;

    match outcome {
        DownloadOutcome::Failed(message) => assert!(message.contains("does not match its pinned checksum"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(*unzip.extracted.lock().unwrap(), 0, "a mismatching archive is never unpacked");
    assert!(leftovers(data.path()).is_empty(), "{:?}", leftovers(data.path()));
}

#[tokio::test]
async fn a_source_without_a_pin_is_never_requested() {
    let data = tempfile::tempdir().unwrap();
    let unpinned = [FfmpegCandidate { url: "https://example.test/first.zip", sha256: "" }, SOURCES[1]];
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] }), (SOURCES[1].url, Fetch::Succeeds { chunks: vec![] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    let (outcome, _) = download_from(&unpinned, data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;

    assert!(matches!(&outcome, DownloadOutcome::Done { source, .. } if source == SOURCES[1].url), "{outcome:?}");
    assert_eq!(network.requested(), [SOURCES[1].url]);
}

#[tokio::test]
async fn the_pin_is_compared_without_regard_to_letter_case() {
    let data = tempfile::tempdir().unwrap();
    let upper = [FfmpegCandidate { url: "https://example.test/first.zip", sha256: ZIP_SHA256.to_uppercase().leak() }];
    let network = Network::new(&[(first_url(), Fetch::Succeeds { chunks: vec![] })]);
    let probes = Probes::new(&[(&downloaded_ffmpeg_path(data.path()).to_string_lossy(), available("8.1.2"))]);
    let (outcome, _) = download_from(&upper, data.path(), &network, &Unzip::with_binary(), &probes, &AtomicBool::new(false)).await;
    assert!(matches!(outcome, DownloadOutcome::Done { .. }), "{outcome:?}");
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

#[test]
fn the_download_replies_have_the_shapes_the_renderer_reads() {
    let done = DownloadOutcome::Done { path: PathBuf::from("/data/ffmpeg/ffmpeg.exe"), version: Some("8.1.2".into()), source: "https://example.com/a.zip".into() };
    assert_eq!(
        download_reply(&done),
        json!({ "ok": true, "path": "/data/ffmpeg/ffmpeg.exe", "version": "8.1.2", "source": "https://example.com/a.zip" })
    );
    let no_version = DownloadOutcome::Done { path: PathBuf::from("/x"), version: None, source: "u".into() };
    assert_eq!(download_reply(&no_version)["version"], json!(null));
    assert_eq!(download_reply(&DownloadOutcome::Canceled), json!({ "ok": false, "canceled": true }));
    assert_eq!(download_reply(&DownloadOutcome::Failed("boom".into())), json!({ "ok": false, "error": "boom" }));
}

#[test]
fn the_capability_prefers_the_nas_then_this_pc_then_nothing() {
    let server = available("7.1");
    let local = LocalFfmpeg { path: "ffmpeg".into(), source: FfmpegSource::Path, version: Some("6.0".into()) };

    assert_eq!(capability_reply(&server, Some(&local)), json!({ "ok": true, "mode": "server", "version": "7.1" }));
    assert_eq!(capability_reply(&unavailable(), Some(&local)), json!({ "ok": true, "mode": "local", "source": "path" }));
    assert_eq!(capability_reply(&unavailable(), None), json!({ "ok": true, "mode": "none" }));
}

#[test]
fn a_nas_without_a_reported_version_still_counts() {
    let server = FfmpegProbe { available: true, version: None };
    assert_eq!(capability_reply(&server, None), json!({ "ok": true, "mode": "server", "version": null }));
}
