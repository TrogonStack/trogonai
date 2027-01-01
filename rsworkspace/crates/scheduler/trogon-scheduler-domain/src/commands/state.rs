use buffa::MessageField;
use std::ops::Deref;
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_scheduler_proto::{ScheduleEventCase, ScheduleStatusKind, state_v1, v1};

use super::domain::{Lifecycle, LifecycleError};

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleState(state_v1::State, Lifecycle);

impl ScheduleState {
    pub fn lifecycle(&self) -> Lifecycle {
        self.1
    }

    pub(super) fn is_completed(&self) -> bool {
        self.0.completed == Some(true)
    }
}

impl Default for ScheduleState {
    fn default() -> Self {
        Self(
            state_v1::State {
                state: Some(state_v1::StateValue::from(Lifecycle::Missing).into()),
                last_occurrence_at: MessageField::default(),
                last_occurrence_sequence: None,
                schedule: MessageField::default(),
                pending_occurrence_at: MessageField::default(),
                completed: None,
            },
            Lifecycle::Missing,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleTerminalReason {
    Removed,
}

impl Terminal for ScheduleState {
    type Reason = ScheduleTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        match state.lifecycle() {
            Lifecycle::Deleted => Some(ScheduleTerminalReason::Removed),
            Lifecycle::Missing | Lifecycle::PresentEnabled | Lifecycle::PresentDisabled => None,
        }
    }
}

impl Deref for ScheduleState {
    type Target = state_v1::State;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state_v1::State> for ScheduleState {
    type Error = LifecycleError;

    fn try_from(value: state_v1::State) -> Result<Self, Self::Error> {
        let lifecycle = Lifecycle::from_wire(value.state)?;
        Ok(Self(value, lifecycle))
    }
}

impl From<ScheduleState> for state_v1::State {
    fn from(value: ScheduleState) -> Self {
        value.0
    }
}

impl AsRef<state_v1::State> for ScheduleState {
    fn as_ref(&self) -> &state_v1::State {
        &self.0
    }
}

impl StateSnapshot for ScheduleState {
    type Payload = state_v1::State;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("protobuf schedule created event is missing schedule")]
    MissingSchedule,
    #[error("protobuf schedule created event is missing status")]
    MissingStatus,
    #[error("protobuf schedule event is not supported by command state")]
    UnsupportedEvent,
    #[error("protobuf schedule occurrence event is missing occurrence_at")]
    MissingOccurrenceAt,
    #[error("protobuf schedule occurrence event is missing occurrence_sequence")]
    MissingOccurrenceSequence,
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
}

impl Evolve<v1::ScheduleEvent> for ScheduleState {
    type Error = EvolveError;

    fn evolve(self, event: &v1::ScheduleEvent) -> Result<Self, Self::Error> {
        let Self(mut state, current_state) = self;
        let next_state = match &event.event {
            Some(ScheduleEventCase::ScheduleCreated(inner)) => {
                // A creation event must carry the schedule and a resolvable status; reject malformed
                // ones rather than promoting them to a present state with empty/assumed fields.
                if inner.schedule.as_option().is_none() {
                    return Err(EvolveError::MissingSchedule);
                }
                let status = inner.status.as_option().ok_or(EvolveError::MissingStatus)?;
                let status_kind = status.kind.as_ref().ok_or(EvolveError::MissingStatus)?;
                state.last_occurrence_at = MessageField::default();
                state.last_occurrence_sequence = None;
                state.pending_occurrence_at = MessageField::default();
                state.completed = None;
                state.schedule = inner.schedule.clone();
                if current_state == Lifecycle::Deleted {
                    Lifecycle::Deleted
                } else if matches!(status_kind, ScheduleStatusKind::Paused(_)) {
                    Lifecycle::PresentDisabled
                } else {
                    Lifecycle::PresentEnabled
                }
            }
            Some(ScheduleEventCase::ScheduleRemoved(_)) => {
                state.pending_occurrence_at = MessageField::default();
                Lifecycle::Deleted
            }
            Some(ScheduleEventCase::SchedulePaused(_)) => {
                if current_state == Lifecycle::Deleted {
                    Lifecycle::Deleted
                } else {
                    Lifecycle::PresentDisabled
                }
            }
            Some(ScheduleEventCase::ScheduleResumed(_)) => {
                if current_state == Lifecycle::Deleted {
                    Lifecycle::Deleted
                } else {
                    // Resume is the boundary that discards an unrecorded paused wakeup
                    // so scheduling can re-arm from durable occurrence progress.
                    state.pending_occurrence_at = MessageField::default();
                    Lifecycle::PresentEnabled
                }
            }
            Some(ScheduleEventCase::ScheduleOccurrenceRecorded(inner)) => {
                let occurrence_at = inner
                    .occurrence_at
                    .as_option()
                    .ok_or(EvolveError::MissingOccurrenceAt)?;
                state.last_occurrence_at = MessageField::some(occurrence_at.clone());
                state.last_occurrence_sequence = Some(
                    inner
                        .occurrence_sequence
                        .ok_or(EvolveError::MissingOccurrenceSequence)?,
                );
                state.pending_occurrence_at = MessageField::default();
                current_state
            }
            Some(ScheduleEventCase::ScheduleOccurrenceScheduled(inner)) => {
                let occurrence_at = inner
                    .occurrence_at
                    .as_option()
                    .ok_or(EvolveError::MissingOccurrenceAt)?;
                state.pending_occurrence_at = MessageField::some(occurrence_at.clone());
                current_state
            }
            Some(ScheduleEventCase::ScheduleCompleted(_)) => {
                state.pending_occurrence_at = MessageField::default();
                state.completed = Some(true);
                current_state
            }
            None => return Err(EvolveError::UnsupportedEvent),
        };

        state.state = Some(state_v1::StateValue::from(next_state).into());
        Ok(Self(state, next_state))
    }
}

#[cfg(test)]
mod tests;
