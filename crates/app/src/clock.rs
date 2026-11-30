//! The local time of day, for saying when the reading shown was taken; the platform reads the
//! time zone (`platform::clock`).

use crate::platform::clock::local;

/// Now as local "HH:MM:SS".
pub fn now() -> String {
    let t = local(unix_now());
    format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

/// When a process started, `at` in seconds since the Unix epoch: local "HH:MM" today, else
/// "Nov 24 13:52", with the year when it isn't this one.
pub fn started(at: i64) -> String {
    started_on(&local(at), &local(unix_now()))
}

/// A moment as the local clock and calendar show it.
pub struct Local {
    pub year: i32,
    /// From 0.
    pub day_of_year: u32,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

fn started_on(at: &Local, now: &Local) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let time = format!("{:02}:{:02}", at.hour, at.minute);
    let day = format!("{} {}", MONTHS[at.month as usize - 1], at.day);
    if at.year != now.year {
        format!("{day} {} {time}", at.year)
    } else if at.day_of_year != now.day_of_year {
        format!("{day} {time}")
    } else {
        time
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::{Local, started_on};

    /// `month` from 1, `day_of_year` from 0.
    fn tm(year: i32, month: u32, day: u32, day_of_year: u32, hour: u32, minute: u32) -> Local {
        Local {
            year,
            day_of_year,
            month,
            day,
            hour,
            minute,
            second: 0,
        }
    }

    #[test]
    fn start_times_say_the_date_unless_today_and_the_year_unless_this_one() {
        let new_year = tm(2027, 1, 1, 0, 0, 5);
        assert_eq!(started_on(&tm(2027, 1, 1, 0, 0, 1), &new_year), "00:01");
        assert_eq!(
            started_on(&tm(2026, 12, 31, 364, 23, 58), &new_year),
            "Dec 31 2026 23:58"
        );
        let later = tm(2027, 11, 30, 333, 13, 0);
        assert_eq!(
            started_on(&tm(2027, 11, 24, 327, 3, 38), &later),
            "Nov 24 03:38"
        );
        // The same day of another year is not today.
        let a_year_ago = tm(2026, 11, 30, 333, 13, 0);
        assert_eq!(started_on(&a_year_ago, &later), "Nov 30 2026 13:00");
    }
}
