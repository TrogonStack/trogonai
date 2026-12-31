use chrono::{DateTime, Utc};
use trogon_decider_runtime::{
    Active, CommandSnapshotPolicy, Decider, Decision, Events, FrequencySnapshot, WritePrecondition,
};
use trogonai_scheduler_proto::v1;

use super::domain::{
    OccurrenceCursor, RecurrenceError, RecurrenceStep, ScheduleId, ScheduleOccurrenceSequence,
    ScheduleOccurrenceSequenceError,
};

#[derive(Debug, Clone)]
pub struct RecordScheduleOccurrence {
    pub id: ScheduleId,
    pub occurrence_at: DateTime<Utc>,
    /// Wall-clock instant used for the durable expiry decision.
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordScheduleOccurrenceError {
    #[error("schedule '{id}' does not exist")]
    ScheduleNotFound { id: ScheduleId },
    #[error("schedule '{id}' already recorded occurrence at {last_recorded_at}")]
    OccurrenceAlreadyRecorded {
        id: ScheduleId,
        occurrence_at: DateTime<Utc>,
        last_recorded_at: DateTime<Utc>,
    },
    #[error("schedule '{id}' did not plan an occurrence at {occurrence_at}")]
    OccurrenceNotPending {
        id: ScheduleId,
        occurrence_at: DateTime<Utc>,
        pending_occurrence_at: Option<DateTime<Utc>>,
    },
    #[error("schedule occurrence sequence could not advance: {source}")]
    OccurrenceSequence {
        #[from]
        source: ScheduleOccurrenceSequenceError,
    },
    #[error("next recurrence occurrence could not be calculated: {source}")]
    NextOccurrence {
        #[from]
        source: RecurrenceError,
    },
}

impl RecordScheduleOccurrence {
    pub fn new(id: ScheduleId, occurrence_at: DateTime<Utc>, recorded_at: DateTime<Utc>) -> Self {
        Self {
            id,
            occurrence_at,
            recorded_at,
        }
    }
}

impl Decider for RecordScheduleOccurrence {
    type StreamId = ScheduleId;
    type State = super::OccurrenceState;
    type Event = v1::ScheduleEvent;
    type DecideError = RecordScheduleOccurrenceError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let definition = state
            .definition()
            .ok_or_else(|| RecordScheduleOccurrenceError::ScheduleNotFound { id: command.id.clone() })?;
        if let Some(last_recorded_at) = state.last()
            && last_recorded_at >= command.occurrence_at
        {
            return Err(RecordScheduleOccurrenceError::OccurrenceAlreadyRecorded {
                id: command.id.clone(),
                occurrence_at: command.occurrence_at,
                last_recorded_at,
            });
        }

        // A matching pending occurrence proves that the wakeup was armed before a pause.
        let pending_occurrence_at = state.pending();
        if pending_occurrence_at != Some(command.occurrence_at) {
            return Err(RecordScheduleOccurrenceError::OccurrenceNotPending {
                id: command.id.clone(),
                occurrence_at: command.occurrence_at,
                pending_occurrence_at,
            });
        }

        let occurrence_sequence = ScheduleOccurrenceSequence::next_after(state.last_sequence())?;
        let window = definition
            .catchup_window
            .unwrap_or(crate::constants::DEFAULT_CATCHUP_WINDOW);
        let expired = (command.recorded_at - command.occurrence_at)
            .to_std()
            .is_ok_and(|lateness| lateness > window);
        let recorded = v1::ScheduleEvent {
            event: Some(
                v1::ScheduleOccurrenceRecorded {
                    expired: expired.then_some(true),
                    schedule_id: command.id.to_string(),
                    occurrence_sequence: Some(occurrence_sequence.as_u64()),
                    occurrence_at: buffa::MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(
                        &command.occurrence_at,
                    )),
                    recorded_at: buffa::MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(
                        &command.recorded_at,
                    )),
                }
                .into(),
            ),
        };
        let step = definition
            .recurrence
            .plan_next(OccurrenceCursor::after(command.occurrence_at))?;

        // A paused schedule never arms the next wakeup, but an exhausted
        // recurrence is still finished: it must still complete, just without
        // planning a follow-up occurrence.
        if state.paused() && matches!(step, RecurrenceStep::Occurrence { .. }) {
            return Ok(Decision::event(recorded));
        }

        let follow_up = recurrence_event(
            &command.id.to_string(),
            step,
            occurrence_sequence.as_u64(),
            command.recorded_at,
        )?;

        Ok(Decision::events(Events::from_first(recorded, vec![follow_up])))
    }
}

/// Translates the aggregate's recurrence decision into the follow-up schedule
/// event the command raises, advancing the gapless occurrence sequence when a
/// further occurrence is armed.
fn recurrence_event(
    schedule_id: &str,
    step: RecurrenceStep,
    last_sequence: u64,
    scheduled_at: DateTime<Utc>,
) -> Result<v1::ScheduleEvent, RecordScheduleOccurrenceError> {
    let event = match step {
        RecurrenceStep::Occurrence { at } => {
            let sequence = ScheduleOccurrenceSequence::next_after(last_sequence)?;
            v1::ScheduleOccurrenceScheduled {
                schedule_id: schedule_id.to_string(),
                occurrence_sequence: Some(sequence.as_u64()),
                occurrence_at: buffa::MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(&at)),
                scheduled_at: buffa::MessageField::some(trogonai_base_proto::convert::timestamp_from_datetime(
                    &scheduled_at,
                )),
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

impl CommandSnapshotPolicy for RecordScheduleOccurrence {
    type SnapshotPolicy = FrequencySnapshot;
    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::COMMAND_SNAPSHOT_POLICY;
}

#[cfg(test)]
mod tests;
