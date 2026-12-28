//! How many transfers run at once (the `transferConcurrency` setting), from
//! `electron/transfer/concurrency.js`.
//!
//! The cap stays below OpenSSH's default of 10 sessions per connection: every
//! running job holds one SFTP channel on its connection's single SSH
//! connection, and a server that refuses a channel fails the job with
//! `Channel open failure`.

use serde_json::Value;

pub const DEFAULT_TRANSFER_CONCURRENCY: usize = 4;
pub const MAX_TRANSFER_CONCURRENCY: usize = 8;

/// The setting as a whole number of transfers, 1 to 8: the value rounded down
/// and clamped (`Infinity` is 8, `-Infinity` and anything below 1 is 1).
/// `None` (not a number) and `NaN` are the default, 4.
pub fn transfer_concurrency(setting: Option<f64>) -> usize {
    match setting {
        Some(number) if !number.is_nan() => {
            // `as usize` saturates: infinity is the cap, anything below 1 is 1.
            (number.floor().clamp(1.0, MAX_TRANSFER_CONCURRENCY as f64)) as usize
        }
        _ => DEFAULT_TRANSFER_CONCURRENCY,
    }
}

/// Reads the setting from a config value: a JSON number is `Some`; a string
/// (even a numeric one), `null`, an object, a boolean or an array is `None`.
pub fn concurrency_setting(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}
