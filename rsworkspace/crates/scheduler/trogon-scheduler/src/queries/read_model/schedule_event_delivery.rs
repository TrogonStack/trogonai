use std::time::Duration;

use serde::{Deserialize, Serialize};
use trogonai_proto::convert::{DurationConversionError, duration_from_std};
use trogonai_proto::scheduler::schedules::v1;

use super::ScheduleEventSamplingSource;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleEventDelivery {
    NatsMessage {
        subject: String,
        /// Full-precision message TTL, mirroring the schedule interval's fidelity.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl: Option<Duration>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<ScheduleEventSamplingSource>,
    },
}

impl TryFrom<&ScheduleEventDelivery> for v1::Delivery {
    type Error = DurationConversionError;

    fn try_from(value: &ScheduleEventDelivery) -> Result<Self, Self::Error> {
        let ScheduleEventDelivery::NatsMessage { subject, ttl, source } = value;
        Ok(Self {
            kind: Some(
                v1::delivery::NatsMessage {
                    subject: subject.clone(),
                    ttl: ttl.map(duration_from_std).transpose()?.into(),
                    source: source.as_ref().map(v1::delivery::nats_message::Source::from).into(),
                }
                .into(),
            ),
        })
    }
}
