use serde::{Deserialize, Serialize};
use trogonai_proto::scheduler::schedules::v1::delivery::nats_message::{LatestFromSubject, Source};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ScheduleEventSamplingSource {
    LatestFromSubject { subject: String },
}

impl From<&ScheduleEventSamplingSource> for Source {
    fn from(value: &ScheduleEventSamplingSource) -> Self {
        let ScheduleEventSamplingSource::LatestFromSubject { subject } = value;
        Self {
            kind: Some(
                LatestFromSubject {
                    subject: subject.clone(),
                }
                .into(),
            ),
        }
    }
}
