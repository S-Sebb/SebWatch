use crate::clock::Local;

/// The time of day in UTC, and no date: nothing asks Windows for a start time yet.
pub fn local(seconds: i64) -> Local {
    let of_day = seconds.rem_euclid(86_400) as u32;
    Local {
        year: 1970,
        day_of_year: 0,
        month: 1,
        day: 1,
        hour: of_day / 3600,
        minute: of_day / 60 % 60,
        second: of_day % 60,
    }
}
