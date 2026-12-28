//! Acceptance tests for the debounce and size-stability tracker, driven by a
//! manual clock and a scripted size probe. Each test names the JavaScript
//! test it mirrors in `electron/watcher.test.js`; where the port deliberately
//! differs, the comment says how.

mod watcher_support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use watcher_support::*;
use winraid_lib::watcher::{Stability, StabilityPolicy, StabilityTracker, ELECTRON_POLICY};

struct Rig {
    tracker: StabilityTracker,
    clock: Arc<ManualClock>,
    probe: Arc<FakeProbe>,
}

fn rig() -> Rig {
    rig_with(ELECTRON_POLICY)
}

fn rig_with(policy: StabilityPolicy) -> Rig {
    let clock = Arc::new(ManualClock::default());
    let probe = Arc::new(FakeProbe::default());
    let tracker = StabilityTracker::new(policy, clock.clone(), probe.clone());
    Rig { tracker, clock, probe }
}

impl Rig {
    /// Moves the clock to `ms` (absolute), polling at every deadline on the
    /// way and at `ms` itself.
    fn run_to(&mut self, ms: u64) -> Vec<Stability> {
        let target = Duration::from_millis(ms);
        let mut outcomes = self.tracker.poll();
        let mut guard = 0;
        while let Some(deadline) = self.tracker.next_deadline() {
            if deadline > target {
                break;
            }
            if deadline > self.clock.now_ms_duration() {
                self.clock.set(deadline);
            }
            outcomes.extend(self.tracker.poll());
            guard += 1;
            assert!(guard < 100_000, "the tracker never ran out of due work");
        }
        self.clock.set(target);
        outcomes.extend(self.tracker.poll());
        outcomes
    }

    fn note_at(&mut self, ms: u64, path: &Path, initial: bool) -> Vec<Stability> {
        let outcomes = self.run_to(ms);
        self.tracker.note_event(path.to_path_buf(), initial);
        outcomes
    }
}

trait ClockExt {
    fn now_ms_duration(&self) -> Duration;
}
impl ClockExt for ManualClock {
    fn now_ms_duration(&self) -> Duration {
        Duration::from_millis(self.now_ms())
    }
}

fn movie() -> PathBuf {
    root().join("movie.mkv")
}

fn ready_at(path: &Path, initial: bool) -> Stability {
    Stability::Ready { path: path.to_path_buf(), initial }
}

// The timing constants match electron/watcher.js (parity check; passes today).
#[test]
fn electron_policy_matches_the_electron_watcher_timing() {
    assert_eq!(ELECTRON_POLICY.debounce, Duration::from_millis(DEBOUNCE_MS));
    assert_eq!(ELECTRON_POLICY.poll_interval, Duration::from_millis(POLL_MS));
    assert_eq!(ELECTRON_POLICY.stable_polls, 3);
}

// ---------------------------------------------------------------------------
// a file is reported once it is stable
// ---------------------------------------------------------------------------

// JS: a file is reported once it is stable › reports an unchanging file 3500 ms after its add event, not before
#[test]
fn reports_an_unchanging_file_3500_ms_after_its_event_not_before() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1000);
    rig.tracker.note_event(movie(), false);

    assert!(rig.run_to(READY_AFTER_MS - 1).is_empty());
    assert_eq!(rig.run_to(READY_AFTER_MS), vec![ready_at(&movie(), false)]);
    assert!(!rig.tracker.is_tracked(&movie()));
}

// JS: a file is reported once it is stable › does not touch the file at all during the debounce window
#[test]
fn does_not_touch_the_file_during_the_debounce_window() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1000);
    rig.tracker.note_event(movie(), false);

    rig.run_to(DEBOUNCE_MS + POLL_MS - 1);
    assert!(rig.probe.calls().is_empty());
    rig.run_to(DEBOUNCE_MS + POLL_MS);
    assert_eq!(rig.probe.calls(), vec![movie()]);
}

// JS: a file is reported once it is stable › polls the size every 500 ms: four polls for a file that never changes
#[test]
fn probes_four_times_for_a_file_that_never_changes() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1000);
    rig.tracker.note_event(movie(), false);

    rig.run_to(READY_AFTER_MS + 5000);
    assert_eq!(rig.probe.calls(), vec![movie(); 4]);
}

// JS: a file is reported once it is stable › does not report a growing file until its size has held for three further polls
#[test]
fn does_not_report_a_growing_file_until_its_size_has_held() {
    let mut rig = rig();
    rig.probe.sizes(&movie(), &[100, 200, 300, 400, 400, 400, 400]);
    rig.tracker.note_event(movie(), false);

    // 400 first seen at 3500; held at 4000, 4500, 5000
    assert!(rig.run_to(4999).is_empty());
    assert_eq!(rig.run_to(5000), vec![ready_at(&movie(), false)]);
}

// JS: a file is reported once it is stable › restarts the stable count when the size changes again after holding
#[test]
fn restarts_the_stable_count_when_the_size_changes_again() {
    let mut rig = rig();
    rig.probe.sizes(&movie(), &[100, 100, 100, 150]);
    rig.tracker.note_event(movie(), false);

    assert!(rig.run_to(4999).is_empty());
    assert_eq!(rig.run_to(5000), vec![ready_at(&movie(), false)]);
}

// JS: a file is reported once it is stable › treats a zero-byte file like any other size (it is reported once stable)
#[test]
fn treats_a_zero_byte_file_like_any_other_size() {
    let mut rig = rig();
    let empty = root().join("empty.txt");
    rig.probe.set(&empty, 0);
    rig.tracker.note_event(empty.clone(), false);

    assert_eq!(rig.run_to(READY_AFTER_MS), vec![ready_at(&empty, false)]);
}

// The `initial` flag rides through to the outcome.
#[test]
fn carries_the_initial_flag_to_the_outcome() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), true);
    assert_eq!(rig.run_to(READY_AFTER_MS), vec![ready_at(&movie(), true)]);
}

// A clock that jumps past several deadlines still probes once per due poll.
#[test]
fn probes_once_per_due_poll_when_the_clock_jumps() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), false);

    rig.clock.set_ms(READY_AFTER_MS + 10_000);
    assert_eq!(rig.tracker.poll(), vec![ready_at(&movie(), false)]);
    assert_eq!(rig.probe.calls_for(&movie()), 4);
}

// ---------------------------------------------------------------------------
// debounce
// ---------------------------------------------------------------------------

// JS: debounce › restarts the 1500 ms wait on every event for the same path and reports once
#[test]
fn restarts_the_wait_on_every_event_and_reports_once() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1000);
    rig.tracker.note_event(movie(), false);
    rig.note_at(1000, &movie(), false);
    rig.note_at(2000, &movie(), false);

    assert!(rig.run_to(2000 + READY_AFTER_MS - 1).is_empty());
    assert_eq!(rig.run_to(2000 + READY_AFTER_MS), vec![ready_at(&movie(), false)]);
}

// JS: debounce › debounces each path on its own
#[test]
fn debounces_each_path_on_its_own() {
    let mut rig = rig();
    let first = root().join("a.mkv");
    let second = root().join("b.mkv");
    rig.probe.set(&first, 1);
    rig.probe.set(&second, 2);
    rig.tracker.note_event(first.clone(), false);
    rig.note_at(1000, &second, false);

    assert_eq!(rig.run_to(READY_AFTER_MS), vec![ready_at(&first, false)]);
    assert_eq!(rig.run_to(READY_AFTER_MS + 1000), vec![ready_at(&second, false)]);
}

// JS: debounce › does not cancel the pending timer on unlink: the file is dropped only because its first poll finds it gone
// (At tracker level nothing is forgotten; the first probe answers NotFound
// and the outcome is Gone. The hub forgets on Removed; see watcher_hub.rs.)
#[test]
fn reports_gone_when_the_first_probe_finds_the_file_missing() {
    let mut rig = rig();
    rig.tracker.note_event(movie(), false);

    assert_eq!(rig.run_to(DEBOUNCE_MS + POLL_MS), vec![Stability::Gone { path: movie() }]);
    assert_eq!(rig.probe.calls(), vec![movie()]);
    assert!(!rig.tracker.is_tracked(&movie()));
}

// JS: debounce › does not report a file added and removed inside the debounce window
#[test]
fn forgetting_a_path_inside_the_debounce_drops_it_without_probing() {
    let mut rig = rig();
    rig.probe.set(&movie(), 10);
    rig.tracker.note_event(movie(), false);
    rig.run_to(200);

    assert!(rig.tracker.forget(&movie()));
    assert!(rig.run_to(READY_AFTER_MS + 5000).is_empty());
    assert!(rig.probe.calls().is_empty());
    assert!(!rig.tracker.forget(&movie()));
}

// JS: debounce › runs a second, parallel stability check when an event arrives after the debounce fired, and reports the file twice
// Deliberate difference: an event for a path that is already checking
// restarts its debounce; there is one check and one report.
#[test]
fn an_event_while_checking_restarts_the_debounce_and_reports_once() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1000);
    rig.tracker.note_event(movie(), false);
    rig.run_to(DEBOUNCE_MS + 100);
    assert_eq!(rig.tracker.checking(), 1);

    rig.tracker.note_event(movie(), false);
    assert_eq!(rig.tracker.checking(), 0);
    assert_eq!(rig.tracker.debouncing(), 1);

    let outcomes = rig.run_to(DEBOUNCE_MS + 100 + READY_AFTER_MS + 10_000);
    assert_eq!(outcomes, vec![ready_at(&movie(), false)]);
}

// The latest event's initial flag wins (JS: initial scan › lets a live event
// that lands inside the debounce of a scanned file win).
#[test]
fn the_latest_events_initial_flag_wins() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), true);
    rig.note_at(100, &movie(), false);
    assert_eq!(rig.run_to(100 + READY_AFTER_MS), vec![ready_at(&movie(), false)]);
}

// ---------------------------------------------------------------------------
// files that vanish or are busy
// ---------------------------------------------------------------------------

// JS: files that vanish or are busy › drops a file deleted during stability polling, with a warning, and goes back to watching
#[test]
fn reports_gone_for_a_file_deleted_while_checking() {
    let mut rig = rig();
    rig.probe.sizes(&movie(), &[10, 10]);
    rig.tracker.note_event(movie(), false);
    rig.run_to(DEBOUNCE_MS + POLL_MS * 2);
    rig.probe.remove(&movie());

    assert_eq!(rig.run_to(DEBOUNCE_MS + POLL_MS * 3), vec![Stability::Gone { path: movie() }]);
    assert_eq!(rig.tracker.checking(), 0);
    assert_eq!(rig.tracker.current_file(), None);
}

// JS: files that vanish or are busy › treats EBUSY on a poll the same as a deleted file: that file is dropped, not retried
// Deliberate difference: a busy probe restarts the stable count and probing
// goes on; the file is reported once it is readable and stable.
#[test]
fn a_busy_probe_restarts_the_count_and_the_file_is_reported_once_stable() {
    let mut rig = rig();
    rig.probe.script(&movie(), vec![Ok(10), Err(busy()), Ok(10)]);
    rig.tracker.note_event(movie(), false);

    // 2000:10  2500:busy  3000:10 (new baseline)  3500, 4000, 4500: held
    assert!(rig.run_to(4499).is_empty());
    assert_eq!(rig.run_to(4500), vec![ready_at(&movie(), false)]);
}

// JS: files that vanish or are busy › keeps watching after an EBUSY drop: the next event for that file is reported
#[test]
fn a_file_busy_on_its_first_probe_is_still_reported() {
    let mut rig = rig();
    rig.probe.script(&movie(), vec![Err(busy()), Err(io::ErrorKind::PermissionDenied), Ok(10)]);
    rig.tracker.note_event(movie(), false);

    // 2000:busy 2500:denied 3000:10 3500 4000 4500
    assert_eq!(rig.run_to(4500), vec![ready_at(&movie(), false)]);
}

// A file that stays locked is dropped after max_unreadable_polls, not probed forever.
#[test]
fn a_file_that_stays_unreadable_is_dropped_after_the_allowance() {
    let mut rig = rig_with(StabilityPolicy { max_unreadable_polls: 3, ..ELECTRON_POLICY });
    rig.probe.script(&movie(), vec![Err(busy())]);
    rig.tracker.note_event(movie(), false);

    assert!(rig.run_to(DEBOUNCE_MS + POLL_MS * 3 - 1).is_empty());
    assert_eq!(
        rig.run_to(DEBOUNCE_MS + POLL_MS * 3),
        vec![Stability::Unreadable { path: movie(), kind: busy() }]
    );
    assert!(!rig.tracker.is_tracked(&movie()));
    assert_eq!(rig.tracker.next_deadline(), None);
}

// ---------------------------------------------------------------------------
// counts and the current file (JS: watcher states)
// ---------------------------------------------------------------------------

// JS: watcher states › shows enqueueing and the file name while a file is being checked, then watching again
#[test]
fn counts_a_path_as_debouncing_then_checking_then_done() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), false);
    assert_eq!((rig.tracker.debouncing(), rig.tracker.checking()), (1, 0));
    assert_eq!(rig.tracker.current_file(), None);

    rig.run_to(DEBOUNCE_MS);
    assert_eq!((rig.tracker.debouncing(), rig.tracker.checking()), (0, 1));
    assert_eq!(rig.tracker.current_file(), Some("movie.mkv".to_string()));

    rig.run_to(READY_AFTER_MS);
    assert_eq!((rig.tracker.debouncing(), rig.tracker.checking()), (0, 0));
    assert_eq!(rig.tracker.current_file(), None);
}

// JS: watcher states › names the most recently started file while several are checked, until all are done
#[test]
fn names_the_most_recently_started_file_until_all_are_done() {
    let mut rig = rig();
    let first = root().join("a.mkv");
    let second = root().join("b.mkv");
    rig.probe.set(&first, 1);
    rig.probe.sizes(&second, &[1, 2]);
    rig.tracker.note_event(first.clone(), false);
    rig.tracker.note_event(second.clone(), false);

    rig.run_to(DEBOUNCE_MS);
    assert_eq!(rig.tracker.current_file(), Some("b.mkv".to_string()));

    assert_eq!(rig.run_to(READY_AFTER_MS), vec![ready_at(&first, false)]);
    assert_eq!(rig.tracker.checking(), 1);
    assert_eq!(rig.tracker.current_file(), Some("b.mkv".to_string()));

    assert_eq!(rig.run_to(READY_AFTER_MS + POLL_MS), vec![ready_at(&second, false)]);
    assert_eq!(rig.tracker.current_file(), None);
}

// The current file stays the latest started even when that one finishes first.
#[test]
fn keeps_naming_the_latest_started_file_after_it_finishes_first() {
    let mut rig = rig();
    let slow = root().join("slow.mkv");
    let quick = root().join("quick.mkv");
    rig.probe.sizes(&slow, &[1, 2, 3]);
    rig.probe.set(&quick, 1);
    rig.tracker.note_event(slow.clone(), false);
    rig.note_at(1, &quick, false);

    rig.run_to(1 + READY_AFTER_MS);
    assert_eq!(rig.tracker.checking(), 1);
    assert_eq!(rig.tracker.current_file(), Some("quick.mkv".to_string()));
}

// JS: watcher states › removes a stopped watcher from the list, closes chokidar and drops pending files
#[test]
fn clear_drops_everything_tracked() {
    let mut rig = rig();
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), false);
    rig.tracker.note_event(root().join("b.mkv"), false);
    rig.run_to(DEBOUNCE_MS + POLL_MS);

    rig.tracker.clear();
    assert_eq!((rig.tracker.debouncing(), rig.tracker.checking()), (0, 0));
    assert_eq!(rig.tracker.next_deadline(), None);
    assert!(rig.run_to(READY_AFTER_MS + 5000).is_empty());
}

#[test]
fn forget_under_drops_every_path_inside_a_folder() {
    let mut rig = rig();
    let season = root().join("Season 1");
    rig.tracker.note_event(season.join("e01.mkv"), false);
    rig.tracker.note_event(season.join("deep").join("e02.mkv"), false);
    rig.tracker.note_event(root().join("Season 10").join("e01.mkv"), false);
    rig.tracker.note_event(movie(), false);

    assert_eq!(rig.tracker.forget_under(&season), 2);
    assert!(rig.tracker.is_tracked(&root().join("Season 10").join("e01.mkv")));
    assert!(rig.tracker.is_tracked(&movie()));
    assert_eq!(rig.tracker.debouncing(), 2);
}

#[test]
fn next_deadline_follows_the_earliest_due_step() {
    let mut rig = rig();
    assert_eq!(rig.tracker.next_deadline(), None);
    rig.probe.set(&movie(), 1);
    rig.tracker.note_event(movie(), false);
    assert_eq!(rig.tracker.next_deadline(), Some(Duration::from_millis(DEBOUNCE_MS)));
    rig.run_to(DEBOUNCE_MS);
    assert_eq!(rig.tracker.next_deadline(), Some(Duration::from_millis(DEBOUNCE_MS + POLL_MS)));
}
