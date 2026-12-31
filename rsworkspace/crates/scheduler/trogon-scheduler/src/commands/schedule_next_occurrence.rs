use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::convert::timestamp_from_datetime;
use trogonai_proto::scheduler::schedules::v1;

use super::domain::{
    RecurrenceError, RecurrenceStep, ScheduleId, ScheduleOccurrenceSequence, ScheduleOccurrenceSequenceError,
};

/// Arms the next occurrence for an enabled schedule of any kind.
///
/// Issued by the execution processor when it observes a schedule becoming
/// schedulable (created or resumed). The aggregate calculates the next concrete
/// occurrence and records it as a durable plan, leaving the processor to publish
/// the wakeup without any recurrence math of its own.
#[derive(Debug, Clone)]
pub struct ScheduleNextOccurrence {
    pub id: ScheduleId,
    pub now: DateTime<Utc>,
    activated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleNextOccurrenceError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' is paused")]
    SchedulePaused { id: ScheduleId },
    #[error("schedule '{id}' already has a pending occurrence")]
    AlreadyArmed { id: ScheduleId },
    #[error("schedule '{id}' has already completed its recurrence")]
    AlreadyCompleted { id: ScheduleId },
    #[error("next recurrence occurrence could not be calculated: {source}")]
    NextOccurrence {
        #[from]
        source: RecurrenceError,
    },
    #[error("schedule occurrence sequence could not advance: {source}")]
    OccurrenceSequence {
        #[from]
        source: ScheduleOccurrenceSequenceError,
    },
}

impl ScheduleNextOccurrence {
    pub fn new(id: ScheduleId, now: DateTime<Utc>) -> Self {
        Self {
            id,
            now,
            activated_at: now,
        }
    }

    pub(crate) fn activated_at(mut self, at: DateTime<Utc>) -> Self {
        self.activated_at = at.min(self.now);
        self
    }
}

impl Decider for ScheduleNextOccurrence {
    type StreamId = ScheduleId;
    type State = super::OccurrenceState;
    type Event = v1::ScheduleEvent;
    type DecideError = ScheduleNextOccurrenceError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let definition = state
            .definition()
            .ok_or_else(|| ScheduleNextOccurrenceError::ScheduleNotFound { id: command.id.clone() })?;
        if state.paused() {
            return Err(ScheduleNextOccurrenceError::SchedulePaused { id: command.id.clone() });
        }
        if state.completed() {
            return Err(ScheduleNextOccurrenceError::AlreadyCompleted { id: command.id.clone() });
        }
        if state.pending().is_some() {
            return Err(ScheduleNextOccurrenceError::AlreadyArmed { id: command.id.clone() });
        }

        let step = definition.recurrence.plan_activation(
            state.last(),
            command.activated_at,
            command.now,
            definition.catchup_window.is_some(),
        )?;
        let event = recurrence_event(&command.id.to_string(), step, state.last_sequence(), command.now)?;
        Ok(Decision::event(event))
    }
}

/// Translates the aggregate's recurrence decision into the schedule event the
/// command raises, advancing the gapless occurrence sequence when one is armed.
fn recurrence_event(
    schedule_id: &str,
    step: RecurrenceStep,
    last_sequence: u64,
    scheduled_at: DateTime<Utc>,
) -> Result<v1::ScheduleEvent, ScheduleNextOccurrenceError> {
    let event = match step {
        RecurrenceStep::Occurrence { at } => {
            let sequence = ScheduleOccurrenceSequence::next_after(last_sequence)?;
            v1::ScheduleOccurrenceScheduled {
                schedule_id: schedule_id.to_string(),
                occurrence_sequence: Some(sequence.as_u64()),
                occurrence_at: MessageField::some(timestamp_from_datetime(&at)),
                scheduled_at: MessageField::some(timestamp_from_datetime(&scheduled_at)),
            }
            .into()
        }
        RecurrenceStep::Exhausted => v1::ScheduleCompleted {
            schedule_id: schedule_id.to_string(),
            last_occurrence_sequence: Some(last_sequence),
        }
        .into(),
    };

    Ok(v1::ScheduleEvent { event: Some(event) })
}

impl CommandSnapshotPolicy for ScheduleNextOccurrence {
    type SnapshotPolicy = FrequencySnapshot;
    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::COMMAND_SNAPSHOT_POLICY;
}

#[cfg(test)]
mod tests;
