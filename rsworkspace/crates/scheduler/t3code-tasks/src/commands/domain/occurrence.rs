use trogon_scheduler::commands::domain::{ScheduleId, ScheduleIdError};
use trogonai_proto::t3code_tasks::v1alpha1;

use super::{Instant, InstantError};

#[derive(Debug, thiserror::Error)]
pub enum OccurrenceError {
    #[error("occurrence is missing")]
    Missing,
    #[error("sequence starts at 1")]
    Sequence,
    #[error(transparent)]
    ScheduleId(#[from] ScheduleIdError),
    #[error(transparent)]
    Instant(#[from] InstantError),
}

/// One firing of a timer, as named by the delivery headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub schedule_id: ScheduleId,
    pub sequence: u64,
    pub at: Instant,
}

impl TryFrom<Option<&v1alpha1::Occurrence>> for Occurrence {
    type Error = OccurrenceError;

    fn try_from(value: Option<&v1alpha1::Occurrence>) -> Result<Self, Self::Error> {
        let value = value.ok_or(OccurrenceError::Missing)?;
        if value.sequence == 0 {
            return Err(OccurrenceError::Sequence);
        }
        Ok(Self {
            schedule_id: ScheduleId::parse(&value.schedule_id)?,
            sequence: value.sequence,
            at: Instant::from_proto(value.at.as_option())?,
        })
    }
}

impl From<&Occurrence> for v1alpha1::Occurrence {
    fn from(value: &Occurrence) -> Self {
        Self {
            schedule_id: value.schedule_id.to_string(),
            sequence: value.sequence,
            at: buffa::MessageField::some(value.at.to_proto()),
        }
    }
}
