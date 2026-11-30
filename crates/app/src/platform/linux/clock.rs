//! The local time on Linux: libc's `localtime_r`.

use crate::clock::Local;

/// `seconds` since the Unix epoch in the system's time zone.
pub fn local(seconds: i64) -> Local {
    // SAFETY: zeroed is a valid `tm`; `localtime_r` only writes to the values passed in.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&(seconds as libc::time_t), &mut tm) };
    Local {
        year: 1900 + tm.tm_year,
        day_of_year: tm.tm_yday as u32,
        month: tm.tm_mon as u32 + 1,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
    }
}
