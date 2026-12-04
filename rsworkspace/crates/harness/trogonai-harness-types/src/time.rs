//! Typed timestamps and elapsed durations.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

mod constants;
use constants::MS_PER_DAY;
pub(crate) use constants::SECS_PER_DAY;

/// A moment, in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixMillis(i64);

impl UnixMillis {
    /// Takes a millisecond count as it appears in a session file.
    #[must_use]
    pub const fn new(millis: i64) -> Self {
        Self(millis)
    }

    /// Reads a persisted millisecond count, treating `0` as no moment.
    #[must_use]
    pub const fn from_persisted(millis: i64) -> Option<Self> {
        if millis == 0 { None } else { Some(Self(millis)) }
    }

    /// The moment as a millisecond count.
    #[must_use]
    pub const fn as_millis(self) -> i64 {
        self.0
    }

    /// Reads a host clock's answer.
    ///
    /// Answers `None` for a time before the epoch, which a host clock only
    /// reports when the machine's own clock is wrong.
    #[must_use]
    pub fn from_system_time(time: SystemTime) -> Option<Self> {
        let millis = time.duration_since(UNIX_EPOCH).ok()?.as_millis();
        i64::try_from(millis).ok().map(Self)
    }

    /// How long after `earlier` this moment is, or `None` if it is not after.
    #[must_use]
    pub fn since(self, earlier: Self) -> Option<Duration> {
        let elapsed = self.0.checked_sub(earlier.0)?;
        u64::try_from(elapsed).ok().map(Duration::from_millis)
    }

    /// The moment `span` later, or `None` if there is no such moment.
    #[must_use]
    pub fn plus(self, span: Duration) -> Option<Self> {
        let millis = i64::try_from(span.as_millis()).ok()?;
        self.0.checked_add(millis).map(Self)
    }
}

/// A date on the proleptic Gregorian calendar.
///
/// The turn context carries one so a model reasoning about release dates, changelog entries or
/// "last week" has something to reason from; without it, it answers from whenever it was
/// trained. A usage report names its window with one too, which is why the type sits here
/// rather than beside either caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDate {
    /// The year, which may be negative on the proleptic calendar.
    pub year: i64,
    /// The month, 1 through 12.
    pub month: u32,
    /// The day of the month, starting at 1.
    pub day: u32,
}

impl CivilDate {
    /// The UTC date at a Unix millisecond timestamp.
    #[must_use]
    pub const fn from_unix_millis(epoch_ms: i64) -> Self {
        Self::from_unix_days(epoch_ms.div_euclid(MS_PER_DAY))
    }

    /// The UTC date a whole number of days from the epoch.
    ///
    /// Every division floors, which is what makes it work for days before the epoch as well as
    /// after.
    #[must_use]
    pub const fn from_unix_days(days_since_epoch: i64) -> Self {
        let z = days_since_epoch + 719_468;
        let era = z.div_euclid(146_097);
        let day_of_era = z - era * 146_097;
        let year_of_era = (day_of_era - day_of_era.div_euclid(1_460) + day_of_era.div_euclid(36_524)
            - day_of_era.div_euclid(146_096))
        .div_euclid(365);
        let mut year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era.div_euclid(4) - year_of_era.div_euclid(100));
        let month_position = (5 * day_of_year + 2).div_euclid(153);
        let day = day_of_year - (153 * month_position + 2).div_euclid(5) + 1;
        let month = month_position + if month_position < 10 { 3 } else { -9 };
        if month <= 2 {
            year += 1;
        }
        Self {
            year,
            month: month as u32,
            day: day as u32,
        }
    }
}

impl fmt::Display for CivilDate {
    /// Writes the date the way the turn context carries it.
    ///
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A moment on the proleptic Gregorian calendar, counted to the second, in UTC.
///
/// It sits beside [`CivilDate`] rather than in the tool because the conversion is the same
/// arithmetic, and because a second caller wanting a timestamp should find one instead of
/// writing the leap-year rules again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDateTime {
    /// The date the moment falls on.
    pub date: CivilDate,
    /// The hour of the day, 0 through 23.
    pub hour: u32,
    /// The minute of the hour, 0 through 59.
    pub minute: u32,
    /// The second of the minute, 0 through 59.
    pub second: u32,
}

impl CivilDateTime {
    /// The UTC moment a whole number of seconds after the epoch.
    ///
    /// Every division floors, so a moment before the epoch lands on the day
    /// before it with a positive time of day rather than a negative one.
    #[must_use]
    pub const fn from_unix_seconds(seconds: i64) -> Self {
        let day = seconds.div_euclid(SECS_PER_DAY);
        let within_day = seconds.rem_euclid(SECS_PER_DAY);
        Self {
            date: CivilDate::from_unix_days(day),
            hour: (within_day / 3_600) as u32,
            minute: (within_day % 3_600 / 60) as u32,
            second: (within_day % 60) as u32,
        }
    }

    /// The UTC moment at a millisecond timestamp, with the milliseconds dropped.
    #[must_use]
    pub const fn from_unix_millis(at: UnixMillis) -> Self {
        Self::from_unix_seconds(at.as_millis().div_euclid(1_000))
    }
}

impl fmt::Display for CivilDateTime {
    /// Writes the moment the way `file_info` reports a modification time.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}T{:02}:{:02}:{:02}Z",
            self.date, self.hour, self.minute, self.second
        )
    }
}

#[cfg(test)]
mod tests;
