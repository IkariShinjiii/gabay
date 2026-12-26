//! What Gabay asks other computers (or a local console): weather, lyrics, the calendar feed, updates, Shinji OS; and Wi-Fi.
//! Every function blocks; the app calls them off its main thread. Failures are None, false or an empty list, never a panic.
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

pub mod calendar;
mod download;
pub mod lyrics;
pub mod shinji;
pub mod updater;
pub mod weather;
pub mod wifi;

static DIR: OnceLock<PathBuf> = OnceLock::new();
/// The data folder (calendar.bin, and Electron's "Local State" next to it).
pub fn init(dir: PathBuf) {
    let _ = DIR.set(dir);
}
/// The data folder; None before init().
pub(crate) fn data_dir() -> Option<PathBuf> {
    DIR.get().cloned()
}

/// One HTTP client, native TLS and the system proxy. `follow` = whether redirects are followed (Shinji never does).
pub(crate) fn http(follow: bool) -> Option<reqwest::blocking::Client> {
    let policy = if follow { reqwest::redirect::Policy::default() } else { reqwest::redirect::Policy::none() };
    let client = reqwest::blocking::Client::builder().redirect(policy).user_agent("Gabay");
    // Shinji is on this PC: its requests never go through a proxy.
    if follow { client } else { client.no_proxy() }.build().ok()
}

/// A lock that a panic elsewhere cannot poison for good.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// JavaScript's length: UTF-16 code units. The old limits were counted that way.
pub(crate) fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Math.round: halves go up, also for negative numbers.
pub(crate) fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

const DAY_MS: i64 = 86_400_000;

/// Days since 1970-01-01 for a proleptic Gregorian date (month 1-12).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month 1-12, day) for a day count since 1970-01-01.
pub(crate) fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Offset of this PC's clock from UTC at an instant, in ms.
pub(crate) fn local_offset_ms(utc_ms: i64) -> i64 {
    time::OffsetDateTime::from_unix_timestamp(utc_ms.div_euclid(1000))
        .ok()
        .and_then(|t| time::UtcOffset::local_offset_at(t).ok())
        .map_or(0, |o| i64::from(o.whole_seconds()) * 1000)
}

/// Day count of a local (civil) date-time, as if it were UTC, to the real instant. `off` gives the offset at an instant.
pub(crate) fn civil_to_utc(civil: i64, off: impl Fn(i64) -> i64) -> i64 {
    let t = civil - off(civil);
    civil - off(t)
}

/// Milliseconds of a UTC-or-local civil date-time with the day, month and year already checked.
pub(crate) fn civil_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
    days_from_civil(y, mo, d) * DAY_MS + (h * 3600 + mi * 60 + s) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_days_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for z in [-800_000, -1, 0, 1, 11_017, 20_000, 900_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
    }

    #[test]
    fn js_round_rounds_halves_up() {
        assert_eq!(js_round(2.5), 3);
        assert_eq!(js_round(-2.5), -2);
        assert_eq!(js_round(-2.4), -2);
    }
}
