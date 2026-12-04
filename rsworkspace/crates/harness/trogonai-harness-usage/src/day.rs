//! UTC calendar days, counted from the Unix epoch.

use std::fmt;

use serde::{Deserialize, Serialize};
use trogonai_harness_types::time::UnixMillis;

mod constants;
pub use constants::MS_PER_DAY;

/// One UTC day, as days since 1970-01-01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UtcDay(i64);

/// A calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonthDay {
    /// The year.
    pub year: i64,
    /// 1 through 12.
    pub month: u8,
    /// 1 through 31.
    pub day: u8,
}

impl UtcDay {
    /// The day with this number.
    #[must_use]
    pub const fn new(days: i64) -> Self {
        Self(days)
    }

    /// The day number.
    #[must_use]
    pub const fn days(self) -> i64 {
        self.0
    }

    /// The day holding this moment.
    #[must_use]
    pub const fn of(at: UnixMillis) -> Self {
        Self(at.as_millis().div_euclid(MS_PER_DAY))
    }

    /// The day of a civil date, from Howard Hinnant's days-from-civil.
    #[must_use]
    pub const fn civil(year: i64, month: i64, day: i64) -> Self {
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let year_of_era = year - era * 400;
        let day_of_year = (153 * (month + 9).rem_euclid(12) + 2).div_euclid(5) + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era.div_euclid(4) - year_of_era.div_euclid(100) + day_of_year;
        Self(era * 146_097 + day_of_era - 719_468)
    }

    /// The first moment of this day.
    #[must_use]
    pub const fn start(self) -> UnixMillis {
        UnixMillis::new(self.0.saturating_mul(MS_PER_DAY))
    }

    /// This day moved by `days`.
    #[must_use]
    pub const fn plus(self, days: i64) -> Self {
        Self(self.0 + days)
    }

    /// The calendar date, with days before the epoch read as the epoch.
    #[must_use]
    pub const fn month_day(self) -> MonthDay {
        let z = if self.0 < 0 { 0 } else { self.0 } + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z - era * 146_097;
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
        MonthDay {
            year,
            month: month as u8,
            day: day as u8,
        }
    }

    /// The first day of this day's calendar month.
    #[must_use]
    pub const fn month_start(self) -> Self {
        Self(self.0 - (self.month_day().day as i64 - 1))
    }

    /// The first day of the next calendar month.
    #[must_use]
    pub const fn next_month_start(self) -> Self {
        let mut day = self.month_start().0 + 27;
        while Self(day).month_day().day != 1 {
            day += 1;
        }
        Self(day)
    }
}

impl fmt::Display for UtcDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let date = self.month_day();
        write!(f, "{:04}-{:02}-{:02}", date.year, date.month, date.day)
    }
}

/// Reads `YYYY-MM-DD`.
pub(crate) fn parse_date(text: &str) -> Option<UtcDay> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits(&bytes[0..4])?;
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(UtcDay::civil(year, month, day))
}

pub(crate) fn digits(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() {
        return None;
    }
    bytes.iter().try_fold(0i64, |acc, &b| {
        b.is_ascii_digit().then(|| acc * 10 + i64::from(b - b'0'))
    })
}

#[cfg(test)]
mod tests;
