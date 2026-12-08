//! Time of day in the computer's time zone, from the operating system: the
//! app only needs "14:32:07", which isn't worth a time zone library.

/// The time of day `unix` (Unix seconds) falls on in the local time zone,
/// as "14:32:07".
pub fn local_time_of_day(unix: u64) -> String {
    let unix = i64::try_from(unix).unwrap_or(i64::MAX);
    time_of_day(unix, local_offset(unix))
}

/// The time of day at `unix` plus `offset` seconds, as "14:32:07".
pub fn time_of_day(unix: i64, offset: i32) -> String {
    let seconds = (unix.saturating_add(i64::from(offset))).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// How far ahead of UTC local time is at `unix`, in seconds, daylight
/// saving included. 0 when the system can't say.
#[cfg(unix)]
fn local_offset(unix: i64) -> i32 {
    // `time_t` is 32 bits on some systems.
    let Some(time) = libc::time_t::try_from(unix).ok() else {
        return 0;
    };
    // SAFETY: `localtime_r` only reads `time` and writes the `tm` it is given,
    // which lives for the whole call. It is the thread-safe variant.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return 0;
    }
    i32::try_from(tm.tm_gmtoff).unwrap_or(0)
}

#[cfg(windows)]
fn local_offset(unix: i64) -> i32 {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    };

    // A FILETIME counts 100 ns from 1601-01-01.
    const TICKS: i64 = 10_000_000;
    const FROM_1601: i64 = 11_644_473_600;
    let Some(ticks) = unix.checked_add(FROM_1601).and_then(|s| s.checked_mul(TICKS)) else {
        return 0;
    };
    let ticks = ticks as u64;
    let utc_file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: each call only reads and writes the structs passed to it, all
    // of which live for the whole call. A null time zone means the current
    // one, with its daylight saving rules for that date.
    let local_ticks = unsafe {
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        let mut local_file: FILETIME = std::mem::zeroed();
        if FileTimeToSystemTime(&utc_file, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) == 0
            || SystemTimeToFileTime(&local, &mut local_file) == 0
        {
            return 0;
        }
        (u64::from(local_file.dwHighDateTime) << 32) | u64::from(local_file.dwLowDateTime)
    };
    i32::try_from((local_ticks as i64 - ticks as i64) / TICKS).unwrap_or(0)
}

#[cfg(not(any(unix, windows)))]
fn local_offset(_unix: i64) -> i32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-08 14:32:07 UTC.
    const AT: i64 = 1_796_740_327;

    #[test]
    fn formats_utc() {
        assert_eq!(time_of_day(AT, 0), "14:32:07");
    }

    #[test]
    fn applies_the_offset() {
        assert_eq!(time_of_day(AT, 3600), "15:32:07");
        assert_eq!(time_of_day(AT, -5 * 3600), "09:32:07");
        assert_eq!(time_of_day(AT, 5 * 3600 + 1800), "20:02:07");
    }

    #[test]
    fn wraps_past_midnight() {
        assert_eq!(time_of_day(AT, 10 * 3600), "00:32:07");
        assert_eq!(time_of_day(AT, -15 * 3600), "23:32:07");
    }

    #[test]
    fn local_offset_is_a_whole_zone() {
        // Whatever zone the tests run in, its offset is within a day and in
        // whole minutes.
        let offset = local_offset(AT);
        assert!(offset.abs() < 86_400);
        assert_eq!(offset % 60, 0);
    }
}
