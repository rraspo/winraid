#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use winraid_lib::desktop::clock::{Clock, Moment};

/// Central Standard Time, UTC-6, the zone of the original report.
pub const CST: i32 = -360;
/// India Standard Time, UTC+5:30: east of UTC, with a half-hour offset.
pub const IST: i32 = 330;

/// 2026-12-05T02:32:00Z: 20:32 on 2026-12-04 in CST, the evening the Electron
/// build opened `2026-12-05.log`.
pub const EVENING_CST_MS: i64 = 1_796_437_920_000;
/// 2026-12-05T05:59:59Z: 23:59:59 on 2026-12-04 in CST.
pub const BEFORE_LOCAL_MIDNIGHT_CST_MS: i64 = 1_796_450_399_000;
/// 2026-12-05T06:00:01Z: 00:00:01 on 2026-12-05 in CST.
pub const AFTER_LOCAL_MIDNIGHT_CST_MS: i64 = 1_796_450_401_000;
/// 2026-12-04T23:59:59Z: 17:59:59 on 2026-12-04 in CST.
pub const BEFORE_UTC_MIDNIGHT_MS: i64 = 1_796_428_799_000;
/// 2026-12-05T00:00:01Z: 18:00:01 on 2026-12-04 in CST.
pub const AFTER_UTC_MIDNIGHT_MS: i64 = 1_796_428_801_000;
/// 2026-12-04T18:00:00Z: 23:30:00 on 2026-12-04 in IST.
pub const LATE_EVENING_IST_MS: i64 = 1_796_407_200_000;
/// 2026-12-04T18:30:01Z: 00:00:01 on 2026-12-05 in IST.
pub const AFTER_LOCAL_MIDNIGHT_IST_MS: i64 = 1_796_409_001_000;

pub fn moment(epoch_ms: i64, utc_offset_minutes: i32) -> Moment {
    Moment { epoch_ms, utc_offset_minutes }
}

/// A clock the test moves by hand.
pub struct FixedClock {
    now: Mutex<Moment>,
}

impl FixedClock {
    pub fn at(epoch_ms: i64, utc_offset_minutes: i32) -> Arc<FixedClock> {
        Arc::new(FixedClock { now: Mutex::new(moment(epoch_ms, utc_offset_minutes)) })
    }

    pub fn set(&self, epoch_ms: i64, utc_offset_minutes: i32) {
        *self.now.lock().unwrap() = moment(epoch_ms, utc_offset_minutes);
    }

    pub fn advance_ms(&self, delta: i64) {
        self.now.lock().unwrap().epoch_ms += delta;
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Moment {
        *self.now.lock().unwrap()
    }
}

/// The repo root (the parent of `src-tauri`).
pub fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("repo root").to_path_buf()
}
