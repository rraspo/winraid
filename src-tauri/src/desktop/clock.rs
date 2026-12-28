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
        let local_ms = self.epoch_ms + i64::from(self.utc_offset_minutes) * MS_PER_MINUTE;
        let days = local_ms.div_euclid(MS_PER_DAY);
        let second_of_day = local_ms.rem_euclid(MS_PER_DAY) / 1000;
        let (year, month, day) = civil_from_days(days);
        LocalParts {
            year,
            month,
            day,
            hour: (second_of_day / 3600) as u32,
            minute: (second_of_day % 3600 / 60) as u32,
            second: (second_of_day % 60) as u32,
        }
    }

    /// The local date as `YYYY-MM-DD`, zero padded.
    pub fn local_date(&self) -> String {
        let parts = self.local();
        format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day)
    }

    /// The local time as `HH:MM:SS`, 24-hour, zero padded: the first eight
    /// characters of `Date.prototype.toTimeString()` in the Electron build.
    pub fn local_time(&self) -> String {
        let parts = self.local();
        format!("{:02}:{:02}:{:02}", parts.hour, parts.minute, parts.second)
    }

    /// The instant at `time` (`HH:MM:SS`) on this moment's local date, in the
    /// same zone, as epoch milliseconds. This is what the Electron `log:tail`
    /// handler computes with `new Date(`${new Date().toDateString()} ${time}`)`.
    /// `None` when `time` is not a valid `HH:MM:SS` (hours 00-23, minutes and
    /// seconds 00-59).
    pub fn at_local_time(&self, time: &str) -> Option<i64> {
        let (hour, minute, second) = parse_hms(time)?;
        let parts = self.local();
        let days = days_from_civil(parts.year, parts.month, parts.day);
        let local_ms = days * MS_PER_DAY + i64::from(hour * 3600 + minute * 60 + second) * 1000;
        Some(local_ms - i64::from(self.utc_offset_minutes) * MS_PER_MINUTE)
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
        let now = chrono::Local::now();
        Moment {
            epoch_ms: now.timestamp_millis(),
            utc_offset_minutes: now.offset().local_minus_utc() / 60,
        }
    }
}

const MS_PER_MINUTE: i64 = 60_000;
const MS_PER_DAY: i64 = 86_400_000;

/// `HH:MM:SS` with two ASCII digits per field, hours 00-23 and minutes and
/// seconds 00-59.
fn parse_hms(time: &str) -> Option<(u32, u32, u32)> {
    let bytes = time.as_bytes();
    if bytes.len() != 8 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let field = |start: usize| -> Option<u32> {
        let (tens, ones) = (bytes[start], bytes[start + 1]);
        if tens.is_ascii_digit() && ones.is_ascii_digit() {
            Some(u32::from(tens - b'0') * 10 + u32::from(ones - b'0'))
        } else {
            None
        }
    };
    let (hour, minute, second) = (field(0)?, field(3)?, field(6)?);
    (hour < 24 && minute < 60 && second < 60).then_some((hour, minute, second))
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The proleptic Gregorian date `days` after 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = (if month_index < 10 { month_index + 3 } else { month_index - 9 }) as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year as i32, month, day)
}
