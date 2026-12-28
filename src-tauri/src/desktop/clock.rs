//! Wall-clock time as the desktop modules see it: an instant plus the local
//! UTC offset in force at that instant. Day logic (which log file a line goes
//! to, when the file rolls over) is computed from the local calendar date,
//! never the UTC one; injecting the clock lets tests pin both the instant and
//! the zone instead of depending on the machine running them.

/// One instant, as milliseconds since the Unix epoch (what `Date.now()`
/// returns in the Electron build), together with the local zone's offset from
/// UTC at that instant, in minutes east of UTC (UTC-6 is `-360`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    pub epoch_ms: i64,
    pub utc_offset_minutes: i32,
}

/// The local calendar fields of a [`Moment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalParts {
    pub year: i32,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl Moment {
    /// The local calendar date and time of this instant: `epoch_ms` shifted
    /// by `utc_offset_minutes`, then split into proleptic Gregorian fields.
    /// Works for instants before 1970 too.
    pub fn local(&self) -> LocalParts {
        unimplemented!()
    }

    /// The local date as `YYYY-MM-DD`, zero padded.
    pub fn local_date(&self) -> String {
        unimplemented!()
    }

    /// The local time as `HH:MM:SS`, 24-hour, zero padded: the first eight
    /// characters of `Date.prototype.toTimeString()` in the Electron build.
    pub fn local_time(&self) -> String {
        unimplemented!()
    }

    /// The instant at `time` (`HH:MM:SS`) on this moment's local date, in the
    /// same zone, as epoch milliseconds. This is what the Electron `log:tail`
    /// handler computes with `new Date(`${new Date().toDateString()} ${time}`)`.
    /// `None` when `time` is not a valid `HH:MM:SS` (hours 00-23, minutes and
    /// seconds 00-59).
    pub fn at_local_time(&self, time: &str) -> Option<i64> {
        let _ = time;
        unimplemented!()
    }
}

/// Where the desktop modules read the current time from.
pub trait Clock: Send + Sync {
    fn now(&self) -> Moment;
}

/// The machine's clock and its current local zone (including daylight
/// saving, when the zone has it).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Moment {
        unimplemented!()
    }
}
