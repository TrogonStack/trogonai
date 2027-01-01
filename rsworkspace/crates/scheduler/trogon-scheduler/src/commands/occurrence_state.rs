use std::time::Duration;

use chrono::{DateTime, Utc};
use trogon_decider_runtime::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogon_scheduler_domain::{EvolveError, ScheduleState, ScheduleTerminalReason};
use trogonai_base_proto::convert::{
    StdDurationConversionError, TimestampConversionError, datetime_from_timestamp, std_from_duration,
};
use trogonai_scheduler_proto::{ScheduleEventCase, state_v1, v1};

use super::domain::{Lifecycle, Recurrence, RecurrenceError};

/// The native occurrence commands need a parsed recurrence. The portable
/// lifecycle commands share the same persisted payload without a timezone database.
#[derive(Debug, Default)]
pub struct OccurrenceState {
    schedule: ScheduleState,
    definition: Option<Definition>,
    last: Option<DateTime<Utc>>,
    pending: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub(super) struct Definition {
    pub recurrence: Recurrence,
    pub catchup_window: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OccurrenceStateError {
    #[error(transparent)]
    Schedule(#[from] EvolveError),
    #[error("present schedule is missing its recurrence definition")]
    MissingSchedule,
    #[error("invalid recurrence definition: {0}")]
    Recurrence(#[from] RecurrenceError),
    #[error("invalid schedule catch-up window: {0}")]
    CatchupWindow(#[from] StdDurationConversionError),
    #[error("invalid last recorded occurrence: {0}")]
    LastRecordedAt(#[source] TimestampConversionError),
    #[error("invalid pending occurrence: {0}")]
    PendingOccurrenceAt(#[source] TimestampConversionError),
}

impl OccurrenceState {
    fn from_schedule(schedule: ScheduleState, previous: Option<Definition>) -> Result<Self, OccurrenceStateError> {
        let definition = match schedule.lifecycle() {
            Lifecycle::Missing | Lifecycle::Deleted => None,
            Lifecycle::PresentDisabled | Lifecycle::PresentEnabled => Some(match previous {
                Some(definition) => definition,
                None => {
                    let wire = schedule
                        .schedule
                        .as_option()
                        .ok_or(OccurrenceStateError::MissingSchedule)?;
                    Definition {
                        recurrence: Recurrence::try_from(wire)?,
                        catchup_window: wire.catchup_window.as_option().map(std_from_duration).transpose()?,
                    }
                }
            }),
        };
        let last = schedule
            .last_occurrence_at
            .as_option()
            .map(datetime_from_timestamp)
            .transpose()
            .map_err(OccurrenceStateError::LastRecordedAt)?;
        let pending = schedule
            .pending_occurrence_at
            .as_option()
            .map(datetime_from_timestamp)
            .transpose()
            .map_err(OccurrenceStateError::PendingOccurrenceAt)?;
        Ok(Self {
            schedule,
            definition,
            last,
            pending,
        })
    }

    pub(super) fn definition(&self) -> Option<&Definition> {
        self.definition.as_ref()
    }

    pub(super) fn paused(&self) -> bool {
        self.schedule.lifecycle() == Lifecycle::PresentDisabled
    }

    pub(super) fn completed(&self) -> bool {
        self.schedule.completed == Some(true)
    }

    pub(super) fn last(&self) -> Option<DateTime<Utc>> {
        self.last
    }

    pub(super) fn pending(&self) -> Option<DateTime<Utc>> {
        self.pending
    }

    pub(super) fn last_sequence(&self) -> u64 {
        self.schedule.last_occurrence_sequence.unwrap_or(0)
    }
}

impl TryFrom<state_v1::State> for OccurrenceState {
    type Error = OccurrenceStateError;

    fn try_from(wire: state_v1::State) -> Result<Self, Self::Error> {
        Self::from_schedule(ScheduleState::try_from(wire).map_err(EvolveError::from)?, None)
    }
}

impl AsRef<state_v1::State> for OccurrenceState {
    fn as_ref(&self) -> &state_v1::State {
        self.schedule.as_ref()
    }
}

impl StateSnapshot for OccurrenceState {
    type Payload = state_v1::State;
}

impl Evolve<v1::ScheduleEvent> for OccurrenceState {
    type Error = OccurrenceStateError;

    fn evolve(self, event: &v1::ScheduleEvent) -> Result<Self, Self::Error> {
        let previous = match &event.event {
            Some(ScheduleEventCase::ScheduleCreated(_)) => None,
            _ => self.definition,
        };
        Self::from_schedule(self.schedule.evolve(event)?, previous)
    }
}

impl Terminal for OccurrenceState {
    type Reason = ScheduleTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        state.reason_for(|occurrence| &occurrence.schedule)
    }
}
