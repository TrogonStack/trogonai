use buffa::MessageField;
use trogonai_base_proto::convert::{DurationConversionError, duration_from_std, timestamp_from_datetime};
use trogonai_scheduler_proto::v1;

use super::{CronExpression, EveryDuration, EveryStartsAt, RRuleExpression, RRuleTimezone, ScheduleTimezone, TimeZone};

#[derive(Debug, Clone, PartialEq)]
pub enum ScheduleEventSchedule {
    At {
        at: chrono::DateTime<chrono::Utc>,
    },
    Every {
        every: EveryDuration,
        starts_at: Option<EveryStartsAt>,
    },
    Cron {
        expr: CronExpression,
        timezone: Option<ScheduleTimezone>,
    },
    RRule {
        dtstart: chrono::DateTime<chrono::Utc>,
        rrule: RRuleExpression,
        timezone: Option<RRuleTimezone>,
        rdate: Vec<chrono::DateTime<chrono::Utc>>,
        exdate: Vec<chrono::DateTime<chrono::Utc>>,
    },
}

impl TryFrom<&ScheduleEventSchedule> for v1::Schedule {
    type Error = DurationConversionError;

    fn try_from(value: &ScheduleEventSchedule) -> Result<Self, Self::Error> {
        let kind = match value {
            ScheduleEventSchedule::At { at } => v1::schedule::At {
                at: MessageField::some(timestamp_from_datetime(at)),
            }
            .into(),
            ScheduleEventSchedule::Every { every, starts_at } => v1::schedule::Every {
                every: MessageField::some(duration_from_std(every.as_duration())?),
                starts_at: starts_at
                    .map(|starts_at| timestamp_from_datetime(&starts_at.as_datetime()))
                    .into(),
            }
            .into(),
            ScheduleEventSchedule::Cron { expr, timezone } => v1::schedule::Cron {
                expr: expr.as_str().to_string(),
                timezone: timezone.as_ref().map(timezone_from).into(),
            }
            .into(),
            ScheduleEventSchedule::RRule {
                dtstart,
                rrule,
                timezone,
                rdate,
                exdate,
            } => v1::schedule::RRule {
                dtstart: MessageField::some(timestamp_from_datetime(dtstart)),
                rrule: rrule.as_str().to_string(),
                timezone: timezone.as_ref().map(timezone_from).into(),
                rdate: rdate.iter().map(timestamp_from_datetime).collect(),
                exdate: exdate.iter().map(timestamp_from_datetime).collect(),
            }
            .into(),
        };
        Ok(v1::Schedule {
            kind: Some(kind),
            ..Default::default()
        })
    }
}

fn timezone_from(value: &TimeZone) -> trogonai_base_proto::google::r#type::TimeZone {
    trogonai_base_proto::google::r#type::TimeZone {
        id: value.id().to_string(),
        version: value.tzdb_version().as_str().to_string(),
    }
}

#[cfg(test)]
mod tests;
