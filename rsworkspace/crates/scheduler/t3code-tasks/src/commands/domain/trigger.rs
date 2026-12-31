use std::collections::BTreeSet;
use std::time::Duration;

use buffa::MessageField;
use chrono_tz::Tz;
use trogonai_proto::t3code_tasks::{TriggerKind, v1alpha1};

use super::{Instant, InstantError};
use crate::constants::{MAX_INTERVAL, MIN_INTERVAL};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TriggerError {
    #[error("trigger is missing")]
    Missing,
    #[error("interval must be between 60 seconds and 366 days")]
    Interval,
    #[error("time of day must be 00:00 to 23:59")]
    TimeOfDay,
    #[error("weekdays are 0 (Sunday) to 6")]
    Weekday,
    #[error("time_zone is not an IANA time zone")]
    TimeZone,
    #[error(transparent)]
    Instant(#[from] InstantError),
}

/// When a task is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    Interval {
        every: Duration,
        starts_at: Instant,
    },
    FixedTime {
        hour: u8,
        minute: u8,
        /// 0 is Sunday. Empty means every day.
        weekdays: BTreeSet<u8>,
        time_zone: Tz,
    },
    Once {
        run_at: Instant,
    },
}

impl TryFrom<Option<&v1alpha1::Trigger>> for Trigger {
    type Error = TriggerError;

    fn try_from(value: Option<&v1alpha1::Trigger>) -> Result<Self, Self::Error> {
        match value.and_then(|trigger| trigger.kind.as_ref()) {
            Some(TriggerKind::Interval(interval)) => {
                let every = interval.every.as_option().ok_or(TriggerError::Interval)?;
                let every = u64::try_from(every.seconds)
                    .ok()
                    .zip(u32::try_from(every.nanos).ok().filter(|nanos| *nanos < 1_000_000_000))
                    .map(|(seconds, nanos)| Duration::new(seconds, nanos))
                    .filter(|every| (MIN_INTERVAL..=MAX_INTERVAL).contains(every))
                    .ok_or(TriggerError::Interval)?;
                Ok(Self::Interval {
                    every,
                    starts_at: Instant::from_proto(interval.starts_at.as_option())?,
                })
            }
            Some(TriggerKind::FixedTime(fixed)) => {
                let hour = u8::try_from(fixed.hour).ok().filter(|hour| *hour < 24);
                let minute = u8::try_from(fixed.minute).ok().filter(|minute| *minute < 60);
                let (Some(hour), Some(minute)) = (hour, minute) else {
                    return Err(TriggerError::TimeOfDay);
                };
                let weekdays = fixed
                    .weekdays
                    .iter()
                    .map(|day| {
                        u8::try_from(*day)
                            .ok()
                            .filter(|day| *day < 7)
                            .ok_or(TriggerError::Weekday)
                    })
                    .collect::<Result<_, _>>()?;
                Ok(Self::FixedTime {
                    hour,
                    minute,
                    weekdays,
                    time_zone: fixed.time_zone.parse().map_err(|_| TriggerError::TimeZone)?,
                })
            }
            Some(TriggerKind::Once(once)) => Ok(Self::Once {
                run_at: Instant::from_proto(once.run_at.as_option())?,
            }),
            None => Err(TriggerError::Missing),
        }
    }
}

impl From<&Trigger> for v1alpha1::Trigger {
    fn from(value: &Trigger) -> Self {
        let kind: TriggerKind = match value {
            Trigger::Interval { every, starts_at } => v1alpha1::trigger::Interval {
                every: MessageField::some(buffa_types::google::protobuf::Duration {
                    seconds: every.as_secs().cast_signed(),
                    nanos: every.subsec_nanos().cast_signed(),
                    ..Default::default()
                }),
                starts_at: MessageField::some(starts_at.to_proto()),
            }
            .into(),
            Trigger::FixedTime {
                hour,
                minute,
                weekdays,
                time_zone,
            } => v1alpha1::trigger::FixedTime {
                hour: u32::from(*hour),
                minute: u32::from(*minute),
                weekdays: weekdays.iter().copied().map(u32::from).collect(),
                time_zone: time_zone.name().to_owned(),
            }
            .into(),
            Trigger::Once { run_at } => v1alpha1::trigger::Once {
                run_at: MessageField::some(run_at.to_proto()),
            }
            .into(),
        };
        Self { kind: Some(kind) }
    }
}
