//! Wall-clock time: the time zone, and local time once the clock has been set (SNTP, see
//! `net::time`).

use std::ffi::CString;

use esp_idf_svc::sys;
use voice_core::settings::TzString;
use w7c_ui::LocalTime;

/// Before this (2024-01-01) the clock hasn't been set since boot.
const PLAUSIBLE_AFTER: sys::time_t = 1_704_067_200;

/// Applies a POSIX TZ string to `localtime_r`.
pub fn set_time_zone(tz: &TzString) {
    let Ok(value) = CString::new(tz.as_str()) else { return };
    // SAFETY: valid C strings; called from one thread at a time (boot, then the UI thread).
    unsafe {
        sys::setenv(c"TZ".as_ptr(), value.as_ptr(), 1);
        sys::tzset();
    }
}

/// Local time, or `None` while the clock is unset.
pub fn local_time() -> Option<LocalTime> {
    local_timestamp().map(|(t, _, _)| t)
}

/// Local time with seconds, and the Unix time, or `None` until the clock has been set.
pub fn local_timestamp() -> Option<(LocalTime, u8, i64)> {
    // SAFETY: `time` and `localtime_r` only write the provided out-parameters.
    unsafe {
        let now = sys::time(std::ptr::null_mut());
        if now < PLAUSIBLE_AFTER {
            return None;
        }
        let mut tm: sys::tm = std::mem::zeroed();
        if sys::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        let time = LocalTime {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u8,
            day: tm.tm_mday as u8,
            weekday: tm.tm_wday as u8,
            hour: tm.tm_hour as u8,
            minute: tm.tm_min as u8,
        };
        Some((time, tm.tm_sec as u8, now as i64))
    }
}
