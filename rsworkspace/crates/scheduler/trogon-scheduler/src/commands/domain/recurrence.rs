use std::str::FromStr;

use chrono::{DateTime, Utc};
use trogonai_proto::convert::{StdDurationConversionError, TimestampConversionError, datetime_from_timestamp};
use trogonai_proto::google::r#type::TimeZone;
use trogonai_proto::scheduler::schedules::{ScheduleKind, v1};

use crate::constants::{PAST_AT_GRACE, PAST_OCCURRENCE_GRACE};

/// Where the aggregate resumes planning occurrences from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OccurrenceCursor {
    /// No occurrence has been recorded; plan the first one as of this instant.
    First { now: DateTime<Utc> },
    /// A recorded creation or resume bounds the first eligible recurring slot.
    ActiveSince(DateTime<Utc>),
    /// The next occurrence strictly after the last recorded one.
    After(DateTime<Utc>),
}

impl OccurrenceCursor {
    pub(crate) fn first(now: DateTime<Utc>) -> Self {
        Self::First { now }
    }

    pub(crate) fn after(instant: DateTime<Utc>) -> Self {
        Self::After(instant)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecurrenceError {
    #[error("schedule has no kind")]
    MissingKind,
    #[error("schedule is missing its {field}")]
    MissingField { field: &'static str },
    #[error("schedule {field} timestamp is invalid: {source}")]
    Timestamp {
        field: &'static str,
        #[source]
        source: TimestampConversionError,
    },
    #[error("schedule every duration is invalid: {source}")]
    EveryDuration {
        #[source]
        source: StdDurationConversionError,
    },
    #[error("schedule every duration must be positive")]
    EveryNotPositive,
    #[error("schedule every starts_at is outside the protobuf timestamp range")]
    EveryStartsAtOutOfRange,
    #[error("schedule timezone '{id}' is not a known IANA timezone")]
    Timezone { id: String },
    #[error("cron expression '{expr}' is invalid: {reason}")]
    CronExpression { expr: String, reason: String },
    #[error("RRULE set could not be expanded")]
    Expansion {
        #[source]
        source: rrule::RRuleError,
    },
}

/// The aggregate's decision about a schedule's next occurrence.
///
/// This is the domain outcome the schedule commands translate into a concrete
/// schedule event; the domain never builds the proto event itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecurrenceStep {
    /// The schedule fires next at this instant.
    Occurrence { at: DateTime<Utc> },
    /// The schedule has no further occurrences.
    Exhausted,
}

/// A parsed schedule definition the aggregate plans occurrences from.
///
/// Built from the persisted proto definition at the command boundary, then
/// planned purely in domain terms so callers never compute an occurrence
/// themselves, whatever the schedule kind.
#[derive(Debug, Clone)]
pub(crate) enum Recurrence {
    At(DateTime<Utc>),
    /// A fixed interval. With a `start`, occurrences are the slots
    /// `start + k * every`; without one the cadence follows the planning cursor.
    Every {
        every: chrono::Duration,
        start: Option<DateTime<Utc>>,
    },
    Cron {
        schedule: Box<cron::Schedule>,
        timezone: chrono_tz::Tz,
    },
    RRule(RRuleRecurrence),
}

#[derive(Debug, Clone)]
pub(crate) struct RRuleRecurrence {
    dtstart: DateTime<Utc>,
    rule: String,
    timezone: rrule::Tz,
    rdate: Vec<DateTime<Utc>>,
    exdate: Vec<DateTime<Utc>>,
}

impl TryFrom<&v1::Schedule> for Recurrence {
    type Error = RecurrenceError;

    fn try_from(schedule: &v1::Schedule) -> Result<Self, Self::Error> {
        match schedule.kind.as_ref().ok_or(RecurrenceError::MissingKind)? {
            ScheduleKind::At(at) => Ok(Self::At(to_utc(
                at.at.as_option().ok_or(RecurrenceError::MissingField { field: "at" })?,
                "at",
            )?)),
            ScheduleKind::Every(message) => {
                let every = message
                    .every
                    .as_option()
                    .ok_or(RecurrenceError::MissingField { field: "every" })?;
                let every = trogonai_proto::convert::std_from_duration(every)
                    .map_err(|source| RecurrenceError::EveryDuration { source })?;
                let every = chrono::Duration::from_std(every).map_err(|_| RecurrenceError::EveryNotPositive)?;
                if every <= chrono::Duration::zero() {
                    return Err(RecurrenceError::EveryNotPositive);
                }
                let start = message
                    .starts_at
                    .as_option()
                    .map(|start| {
                        let start = to_utc(start, "every.starts_at")?;
                        // Stored events were validated on the way in; re-check so a
                        // corrupt value cannot reach the slot arithmetic.
                        crate::commands::domain::EveryStartsAt::new(start)
                            .map(crate::commands::domain::EveryStartsAt::as_datetime)
                            .map_err(|_| RecurrenceError::EveryStartsAtOutOfRange)
                    })
                    .transpose()?;
                Ok(Self::Every { every, start })
            }
            ScheduleKind::Cron(cron) => {
                let schedule =
                    cron::Schedule::from_str(&cron.expr).map_err(|error| RecurrenceError::CronExpression {
                        expr: cron.expr.clone(),
                        reason: error.to_string(),
                    })?;
                Ok(Self::Cron {
                    schedule: Box::new(schedule),
                    timezone: timezone_or_utc(cron.timezone.as_option())?,
                })
            }
            ScheduleKind::Rrule(rrule) => {
                let dtstart = to_utc(
                    rrule
                        .dtstart
                        .as_option()
                        .ok_or(RecurrenceError::MissingField { field: "dtstart" })?,
                    "dtstart",
                )?;
                let rdate = rrule
                    .rdate
                    .iter()
                    .map(|date| to_utc(date, "rdate"))
                    .collect::<Result<Vec<_>, _>>()?;
                let exdate = rrule
                    .exdate
                    .iter()
                    .map(|date| to_utc(date, "exdate"))
                    .collect::<Result<Vec<_>, _>>()?;

                Ok(Self::RRule(RRuleRecurrence {
                    dtstart,
                    rule: rrule.rrule.clone(),
                    timezone: timezone_or_utc(rrule.timezone.as_option())?.into(),
                    rdate,
                    exdate,
                }))
            }
        }
    }
}

impl Recurrence {
    pub(crate) fn plan_activation(
        &self,
        last: Option<DateTime<Utc>>,
        activated_at: DateTime<Utc>,
        now: DateTime<Utc>,
        explicit_window: bool,
    ) -> Result<RecurrenceStep, RecurrenceError> {
        let cursor = match (self, last) {
            (Self::Every { every, .. }, Some(last)) => {
                let Some(at) = interval_on_or_after(last, *every, activated_at) else {
                    return Ok(RecurrenceStep::Exhausted);
                };
                return Ok(RecurrenceStep::Occurrence { at });
            }
            (Self::Cron { .. }, Some(last)) if last < activated_at => OccurrenceCursor::ActiveSince(activated_at),
            (Self::RRule(_), Some(last)) if explicit_window && last < activated_at => {
                OccurrenceCursor::ActiveSince(activated_at)
            }
            (_, Some(last)) => OccurrenceCursor::after(last),
            (_, None) if explicit_window => OccurrenceCursor::ActiveSince(activated_at),
            (Self::Cron { .. } | Self::Every { start: Some(_), .. }, None) => {
                OccurrenceCursor::ActiveSince(activated_at.max(now - PAST_OCCURRENCE_GRACE))
            }
            (_, None) => OccurrenceCursor::first(now),
        };
        self.plan_next(cursor)
    }

    /// Decides the next occurrence relative to `cursor`.
    ///
    /// A first occurrence that fell due at most a grace window ago is still
    /// planned, absorbing processing lag; an older one is skipped (calendar
    /// kinds) or ends the schedule (one-shot).
    pub(crate) fn plan_next(&self, cursor: OccurrenceCursor) -> Result<RecurrenceStep, RecurrenceError> {
        let next = match (self, cursor) {
            (Self::At(at), OccurrenceCursor::ActiveSince(_)) => Some(*at),
            (Self::At(at), OccurrenceCursor::First { now }) => (*at > now - PAST_AT_GRACE).then_some(*at),
            (Self::At(at), OccurrenceCursor::After(last)) => (*at > last).then_some(*at),
            (
                Self::Every { every, start: None },
                OccurrenceCursor::First { now } | OccurrenceCursor::ActiveSince(now) | OccurrenceCursor::After(now),
            ) => now.checked_add_signed(*every),
            (
                Self::Every {
                    every,
                    start: Some(start),
                },
                cursor,
            ) => {
                let (bound, inclusive) = calendar_probe(cursor);
                anchored_slot(*start, *every, bound, inclusive)
            }
            (Self::Cron { schedule, timezone }, cursor) => {
                let (probe, inclusive) = calendar_probe(cursor);
                schedule
                    .after(&(probe - chrono::Duration::seconds(1)).with_timezone(timezone))
                    .map(|date| date.with_timezone(&Utc))
                    .find(|date| if inclusive { *date >= probe } else { *date > probe })
            }
            (Self::RRule(rrule), cursor) => rrule.next(cursor)?,
        };

        Ok(match next {
            Some(at) => RecurrenceStep::Occurrence { at },
            None => RecurrenceStep::Exhausted,
        })
    }
}

/// The earliest slot `start + k * every` (k >= 0) at or after `bound`, or
/// strictly after it when `inclusive` is false. Constant time, and exact in
/// nanoseconds so sub-second cadences keep their phase.
fn anchored_slot(
    start: DateTime<Utc>,
    every: chrono::Duration,
    bound: DateTime<Utc>,
    inclusive: bool,
) -> Option<DateTime<Utc>> {
    let reached = if inclusive { bound <= start } else { bound < start };
    if reached {
        return Some(start);
    }
    let period = every.to_std().ok()?.as_nanos();
    let elapsed = (bound - start).to_std().ok()?.as_nanos();
    let steps = if inclusive {
        elapsed.div_ceil(period)
    } else {
        elapsed / period + 1
    };
    let offset = steps.checked_mul(period)?;
    let delay = chrono::Duration::new(
        (offset / 1_000_000_000).try_into().ok()?,
        (offset % 1_000_000_000).try_into().ok()?,
    )?;
    start.checked_add_signed(delay)
}

// Advance across a deliberate pause in constant time, retaining subsecond
// cadence even when the total elapsed nanoseconds exceed i64.
fn interval_on_or_after(last: DateTime<Utc>, every: chrono::Duration, floor: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if floor <= last {
        return last.checked_add_signed(every);
    }
    let period = every.to_std().ok()?.as_nanos();
    let elapsed = (floor - last).to_std().ok()?.as_nanos();
    let offset = (period - elapsed % period) % period;
    let delay = chrono::Duration::new(
        (offset / 1_000_000_000).try_into().ok()?,
        (offset % 1_000_000_000).try_into().ok()?,
    )?;
    floor.checked_add_signed(delay)
}

impl RRuleRecurrence {
    fn next(&self, cursor: OccurrenceCursor) -> Result<Option<DateTime<Utc>>, RecurrenceError> {
        let tz = self.timezone;
        let mut set = rrule::RRuleSet::new(self.dtstart.with_timezone(&tz))
            .set_from_string(&format!("RRULE:{}", self.rule))
            .map_err(|source| RecurrenceError::Expansion { source })?;

        for date in &self.rdate {
            set = set.rdate(date.with_timezone(&tz));
        }
        for date in &self.exdate {
            set = set.exdate(date.with_timezone(&tz));
        }

        // `RRuleSet::after` is exclusive, so probe one nanosecond earlier for an
        // inclusive cursor to keep an occurrence landing exactly on it.
        let (instant, inclusive) = calendar_probe(cursor);
        let probe = if inclusive {
            instant - chrono::Duration::nanoseconds(1)
        } else {
            instant
        };
        let candidates = set.after(probe.with_timezone(&tz)).all(2).dates;
        Ok(candidates
            .into_iter()
            .map(|date| date.with_timezone(&Utc))
            .find(|date| if inclusive { *date >= instant } else { *date > instant }))
    }
}

/// The instant calendar kinds search from, and whether an occurrence landing
/// exactly on it counts.
fn calendar_probe(cursor: OccurrenceCursor) -> (DateTime<Utc>, bool) {
    match cursor {
        OccurrenceCursor::ActiveSince(at) => (at, true),
        OccurrenceCursor::First { now } => (now - PAST_OCCURRENCE_GRACE, true),
        OccurrenceCursor::After(last) => (last, false),
    }
}

fn to_utc(
    timestamp: &buffa_types::google::protobuf::Timestamp,
    field: &'static str,
) -> Result<DateTime<Utc>, RecurrenceError> {
    datetime_from_timestamp(timestamp).map_err(|source| RecurrenceError::Timestamp { field, source })
}

fn timezone_or_utc(timezone: Option<&TimeZone>) -> Result<chrono_tz::Tz, RecurrenceError> {
    match timezone {
        None => Ok(chrono_tz::UTC),
        Some(timezone) if timezone.id.is_empty() => Ok(chrono_tz::UTC),
        Some(timezone) => chrono_tz::Tz::from_str(&timezone.id).map_err(|_| RecurrenceError::Timezone {
            id: timezone.id.clone(),
        }),
    }
}

#[cfg(test)]
mod tests;
