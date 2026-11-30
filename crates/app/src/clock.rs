//! The local time of day, for saying when the reading shown was taken.

/// Now as local "HH:MM:SS".
pub fn now() -> String {
    let tm = local(unix_now());
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// When a process started, `at` in seconds since the Unix epoch: local "HH:MM" today, else
/// "Nov 24 13:52", with the year when it isn't this one.
pub fn started(at: i64) -> String {
    started_on(&local(at), &local(unix_now()))
}

fn started_on(at: &libc::tm, now: &libc::tm) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let time = format!("{:02}:{:02}", at.tm_hour, at.tm_min);
    let day = format!("{} {}", MONTHS[at.tm_mon as usize], at.tm_mday);
    if at.tm_year != now.tm_year {
        format!("{day} {} {time}", 1900 + at.tm_year)
    } else if at.tm_yday != now.tm_yday {
        format!("{day} {time}")
    } else {
        time
    }
}

fn unix_now() -> libc::time_t {
    // SAFETY: `time` with a null pointer only returns the time.
    unsafe { libc::time(std::ptr::null_mut()) }
}

fn local(seconds: libc::time_t) -> libc::tm {
    // SAFETY: zeroed is a valid `tm`; `localtime_r` only writes to the values passed in.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    tm
}

#[cfg(test)]
mod tests {
    use super::started_on;

    /// `year` since 1900, `mon` from 0, `yday` from 0.
    fn tm(year: i32, mon: i32, mday: i32, yday: i32, hour: i32, min: i32) -> libc::tm {
        // SAFETY: zeroed is a valid `tm`.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_yday) = (year, mon, mday, yday);
        (tm.tm_hour, tm.tm_min) = (hour, min);
        tm
    }

    #[test]
    fn start_times_say_the_date_unless_today_and_the_year_unless_this_one() {
        let new_year = tm(127, 0, 1, 0, 0, 5);
        assert_eq!(started_on(&tm(127, 0, 1, 0, 0, 1), &new_year), "00:01");
        assert_eq!(
            started_on(&tm(126, 11, 31, 364, 23, 58), &new_year),
            "Dec 31 2026 23:58"
        );
        let later = tm(127, 10, 30, 333, 13, 0);
        assert_eq!(
            started_on(&tm(127, 10, 24, 327, 3, 38), &later),
            "Nov 24 03:38"
        );
        // The same day of another year is not today.
        let a_year_ago = tm(126, 10, 30, 333, 13, 0);
        assert_eq!(started_on(&a_year_ago, &later), "Nov 30 2026 13:00");
    }
}
