//! Wall-clock readings of timestamps, for text a person reads.
//!
//! The runtime stores and serializes times in UTC. Text meant for a person reads them
//! in that person's time zone instead, labelled with the zone's abbreviation so
//! a log line or a bug report still says which clock it was.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::time::{CivilDate, CivilDateTime, SECS_PER_DAY};

mod constants;
pub use constants::MAX_TIMESTAMP_MS;
use constants::MAX_ZONE_LABEL_LEN;

/// A zone abbreviation that is safe to put on a terminal.
///
/// `TZ` comes from the environment, so an abbreviation is only shown when it is
/// a short plain token. Anything else falls back to the offset in the `+HHMM`
/// form tzdata uses for zones without a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneLabel(String);

impl ZoneLabel {
    const UTC: &'static str = "UTC";

    fn from_abbreviation(abbreviation: &str, offset_s: i32) -> Self {
        if Self::is_plain(abbreviation) {
            return Self(abbreviation.to_owned());
        }
        let minutes = offset_s.unsigned_abs() / 60;
        let sign = if offset_s < 0 { '-' } else { '+' };
        Self(format!("{sign}{:02}{:02}", minutes / 60, minutes % 60))
    }

    fn is_plain(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_ZONE_LABEL_LEN
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'-')
    }

    /// The label, such as `PDT` or `+0545`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ZoneLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A time zone timestamps can be read in, with the rules that decide its
/// daylight saving time.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone(TimeZone);

impl Zone {
    /// Coordinated Universal Time.
    #[must_use]
    pub fn utc() -> Self {
        Self(TimeZone::UTC)
    }

    /// The zone `TZ` names, or the system's when `TZ` is unset. Falls back to
    /// UTC where a platform has no zone to report.
    #[must_use]
    pub fn system() -> Self {
        Self(TimeZone::system())
    }

    /// A zone from a POSIX `TZ` rule such as `EST5EDT,M3.2.0,M11.1.0`.
    #[must_use]
    pub fn posix(rule: &str) -> Option<Self> {
        TimeZone::posix(rule).ok().map(Self)
    }
}

thread_local! {
    static ACTIVE_ZONE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

/// Keeps a thread reading local time in a chosen zone until it is dropped.
#[derive(Debug)]
#[must_use = "the zone is only pinned while the guard lives"]
pub struct ZonePin(Option<Zone>);

impl Drop for ZonePin {
    fn drop(&mut self) {
        ACTIVE_ZONE.with(|active| *active.borrow_mut() = self.0.take());
    }
}

/// Makes this thread read local time in `zone` instead of the machine's, so
/// rendered text is the same wherever a test runs.
pub fn pin_zone(zone: Zone) -> ZonePin {
    ZonePin(ACTIVE_ZONE.with(|active| active.borrow_mut().replace(zone)))
}

/// A timestamp's calendar date and clock time in one zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalReading {
    date: CivilDate,
    hour: u32,
    minute: u32,
    second: u32,
    millisecond: u32,
    zone: ZoneLabel,
}

impl LocalReading {
    /// Reads `timestamp_ms` in the local zone in effect at that moment, so
    /// daylight saving time follows each timestamp's own date. `None` outside
    /// 1970 through 9999.
    #[must_use]
    pub fn at(timestamp_ms: i64) -> Option<Self> {
        match ACTIVE_ZONE.with(|active| active.borrow().clone()) {
            Some(zone) => Self::in_zone(timestamp_ms, &zone),
            None => Self::in_zone(timestamp_ms, &Zone::system()),
        }
    }

    /// Reads `timestamp_ms` in `zone`, or in UTC when that zone's offset is a
    /// day or more or the shifted time would leave 1970 through 9999. `None`
    /// outside that range.
    #[must_use]
    pub fn in_zone(timestamp_ms: i64, zone: &Zone) -> Option<Self> {
        if !(0..=MAX_TIMESTAMP_MS).contains(&timestamp_ms) {
            return None;
        }
        let (offset_s, abbreviation) = match Timestamp::from_millisecond(timestamp_ms) {
            Ok(at) => {
                let info = zone.0.to_offset_info(at);
                (info.offset().seconds(), info.abbreviation().to_owned())
            }
            Err(_) => (0, ZoneLabel::UTC.to_owned()),
        };
        let shifted_ms = timestamp_ms + i64::from(offset_s) * 1_000;
        let (offset_s, abbreviation, local_ms) =
            if i64::from(offset_s).abs() >= SECS_PER_DAY || !(0..=MAX_TIMESTAMP_MS).contains(&shifted_ms) {
                (0, ZoneLabel::UTC.to_owned(), timestamp_ms)
            } else {
                (offset_s, abbreviation, shifted_ms)
            };
        let civil = CivilDateTime::from_unix_seconds(local_ms.div_euclid(1_000));
        Some(Self {
            date: civil.date,
            hour: civil.hour,
            minute: civil.minute,
            second: civil.second,
            millisecond: local_ms.rem_euclid(1_000) as u32,
            zone: ZoneLabel::from_abbreviation(&abbreviation, offset_s),
        })
    }

    /// The calendar date in the zone.
    #[must_use]
    pub const fn date(&self) -> CivilDate {
        self.date
    }

    /// The hour of the day, 0 through 23.
    #[must_use]
    pub const fn hour(&self) -> u32 {
        self.hour
    }

    /// The minute of the hour, 0 through 59.
    #[must_use]
    pub const fn minute(&self) -> u32 {
        self.minute
    }

    /// The zone's label.
    #[must_use]
    pub const fn zone(&self) -> &ZoneLabel {
        &self.zone
    }
}

impl fmt::Display for LocalReading {
    /// `2026-10-16 13:31:49.123 PDT`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:02}:{:02}:{:02}.{:03} {}",
            self.date, self.hour, self.minute, self.second, self.millisecond, self.zone
        )
    }
}

/// Formats a millisecond timestamp the way a session listing prints it, in the
/// local time zone with its label.
///
/// Out-of-range values answer `"unknown"` rather than guessing.
#[must_use]
pub fn format_session_list_timestamp(millis: i64) -> Cow<'static, str> {
    match LocalReading::at(millis) {
        Some(reading) => Cow::Owned(reading.to_string()),
        None => Cow::Borrowed("unknown"),
    }
}

#[cfg(test)]
mod tests;
