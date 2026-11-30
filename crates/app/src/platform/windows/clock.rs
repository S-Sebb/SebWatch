//! The local time on Windows: the moment as UTC, then in the time zone's rules for that date.

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

use crate::clock::Local;

/// `seconds` since the Unix epoch in the system's time zone; the epoch if it can't be converted.
pub fn local(seconds: i64) -> Local {
    let ticks = (seconds + 11_644_473_600).max(0) as u64 * 10_000_000;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut system, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: each pointer is to a value the call reads or writes; no time zone given means
    // the current one.
    let ok = unsafe {
        FileTimeToSystemTime(&utc, &mut system) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &system, &mut local) != 0
    };
    if !ok {
        local = SYSTEMTIME {
            wYear: 1970,
            wMonth: 1,
            wDay: 1,
            ..Default::default()
        };
    }
    let (year, month, day) = (
        i32::from(local.wYear),
        u32::from(local.wMonth),
        u32::from(local.wDay),
    );
    Local {
        year,
        day_of_year: day_of_year(year, month, day),
        month,
        day,
        hour: local.wHour.into(),
        minute: local.wMinute.into(),
        second: local.wSecond.into(),
    }
}

/// From 0.
fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    const BEFORE: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    BEFORE[month as usize - 1] + u32::from(leap && month > 2) + day - 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn days_count_from_new_year() {
        use super::day_of_year;
        assert_eq!(day_of_year(2027, 1, 1), 0);
        assert_eq!(day_of_year(2026, 12, 31), 364);
        assert_eq!(day_of_year(2028, 12, 31), 365);
        assert_eq!(day_of_year(2026, 11, 30), 333);
    }
}
