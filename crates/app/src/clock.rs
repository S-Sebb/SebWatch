//! The local time of day, for saying when the reading shown was taken.

/// When a process started, `at` in seconds since the Unix epoch: local "HH:MM" today, else
/// "Nov 24 13:52", with the year when it isn't this one.
pub fn started(at: i64) -> String {
    // SAFETY: `time` with a null pointer only returns the time.
    let (at, now) = (
        local(at),
        local(unsafe { libc::time(std::ptr::null_mut()) }),
    );
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let time = format!("{:02}:{:02}", at.tm_hour, at.tm_min);
    let day = format!("{} {}", MONTHS[at.tm_mon as usize], at.tm_mday);
    if at.tm_year != now.tm_year {
        format!("{day} {}", 1900 + at.tm_year)
    } else if at.tm_yday != now.tm_yday {
        format!("{day} {time}")
    } else {
        time
    }
}

fn local(seconds: libc::time_t) -> libc::tm {
    // SAFETY: `localtime_r` only writes to the values passed in.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    tm
}

/// Now as local "HH:MM:SS".
pub fn now() -> String {
    // SAFETY: `time` with a null pointer only returns the time.
    let tm = local(unsafe { libc::time(std::ptr::null_mut()) });
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}
