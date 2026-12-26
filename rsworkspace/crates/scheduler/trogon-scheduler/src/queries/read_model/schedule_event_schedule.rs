use std::time::Duration;

use buffa::MessageField;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use trogonai_proto::convert::{DurationConversionError, duration_from_std, timestamp_from_datetime};
use trogonai_proto::google::r#type::TimeZone;
use trogonai_proto::scheduler::schedules::v1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleEventSchedule {
    At {
        at: DateTime<Utc>,
    },
    Every {
        /// Full-precision interval. The executor formats sub-second intervals as
        /// Go durations, so the read model must not truncate to whole seconds.
        every: Duration,
        /// Cadence anchor; absent for intervals anchored at creation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        starts_at: Option<DateTime<Utc>>,
    },
    Cron {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        /// The IANA database release the timezone was validated against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone_version: Option<String>,
    },
    #[serde(rename = "rrule")]
    RRule {
        dtstart: DateTime<Utc>,
        rrule: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        /// The IANA database release the timezone was validated against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone_version: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rdate: Vec<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exdate: Vec<DateTime<Utc>>,
    },
}

/// The timing alone. [`super::Schedule`] converts with its catch-up window.
impl TryFrom<&ScheduleEventSchedule> for v1::Schedule {
    type Error = DurationConversionError;

    fn try_from(value: &ScheduleEventSchedule) -> Result<Self, Self::Error> {
        let kind = match value {
            ScheduleEventSchedule::At { at } => v1::schedule::At {
                at: MessageField::some(timestamp_from_datetime(at)),
            }
            .into(),
            ScheduleEventSchedule::Every { every, starts_at } => v1::schedule::Every {
                every: MessageField::some(duration_from_std(*every)?),
                starts_at: starts_at.as_ref().map(timestamp_from_datetime).into(),
            }
            .into(),
            ScheduleEventSchedule::Cron {
                expr,
                timezone,
                timezone_version,
            } => v1::schedule::Cron {
                expr: expr.clone(),
                timezone: timezone_to_proto(timezone, timezone_version).into(),
            }
            .into(),
            ScheduleEventSchedule::RRule {
                dtstart,
                rrule,
                timezone,
                timezone_version,
                rdate,
                exdate,
            } => v1::schedule::RRule {
                dtstart: MessageField::some(timestamp_from_datetime(dtstart)),
                rrule: rrule.clone(),
                timezone: timezone_to_proto(timezone, timezone_version).into(),
                rdate: rdate.iter().map(timestamp_from_datetime).collect(),
                exdate: exdate.iter().map(timestamp_from_datetime).collect(),
            }
            .into(),
        };
        Ok(Self {
            kind: Some(kind),
            ..Default::default()
        })
    }
}

fn timezone_to_proto(id: &Option<String>, version: &Option<String>) -> Option<TimeZone> {
    id.as_ref().filter(|id| !id.is_empty()).map(|id| TimeZone {
        id: id.clone(),
        version: version.clone().unwrap_or_default(),
    })
}
