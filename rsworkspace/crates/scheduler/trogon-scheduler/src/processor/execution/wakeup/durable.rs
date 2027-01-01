use chrono::{DateTime, Utc};
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandError, CommandId, DeciderRuntime, DecisionError, Native,
    ReadStreamRequest, ReadStreamResponse, StoreError, StreamAppend, StreamRead,
    stream::{AppendRecoveryError, recover_append},
};
use trogon_std::time::{EpochClock, SystemClock};

use super::journal::{PreparedWakeup, WakeupAppendJournal, WakeupJournalEntry, WakeupJournalError};
use super::{
    RRuleWakeupError, RRuleWakeupOutcome, RRuleWakeupSubjectInput, command_error, ensure_subject_matches_payload,
    wakeup_command_id, wakeup_outcome_from_rejection, wakeup_outcome_from_terminal,
};
use crate::commands::{RecordScheduleOccurrence, domain::ScheduleId};
use crate::processor::execution::reconciliation::RRuleWakeupPayload;

#[derive(Debug, thiserror::Error)]
pub enum DurableWakeupError {
    #[error(transparent)]
    Wakeup(#[from] RRuleWakeupError),
    #[error(transparent)]
    Journal(#[from] WakeupJournalError),
    #[error("the original wakeup append outcome is unresolved")]
    Unresolved(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the original wakeup append requires review")]
    RequiresReview(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl DurableWakeupError {
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Wakeup(error) => error.is_transient(),
            Self::Journal(error) => error.is_transient(),
            Self::Unresolved(_) => true,
            Self::RequiresReview(_) => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DurableRRuleWakeupProcessor<E, J, C = SystemClock> {
    event_store: E,
    journal: J,
    clock: C,
}

impl<E, J> DurableRRuleWakeupProcessor<E, J> {
    pub fn new(event_store: E, journal: J) -> Self {
        Self::with_clock(event_store, journal, SystemClock)
    }
}

impl<E, J, C> DurableRRuleWakeupProcessor<E, J, C> {
    pub fn with_clock(event_store: E, journal: J, clock: C) -> Self {
        Self {
            event_store,
            journal,
            clock,
        }
    }
}

impl<E, J, C> DurableRRuleWakeupProcessor<E, J, C>
where
    E: StreamRead<ScheduleId> + StreamAppend<ScheduleId>,
    J: WakeupAppendJournal,
    C: EpochClock,
{
    pub async fn process(&self, subject: &str, payload: &[u8]) -> Result<RRuleWakeupOutcome, DurableWakeupError> {
        let subject = RRuleWakeupSubjectInput::new(subject);
        let wakeup = RRuleWakeupPayload::decode(payload).map_err(|source| RRuleWakeupError::Payload { source })?;
        let schedule_id = wakeup.schedule_id();
        ensure_subject_matches_payload(&subject, schedule_id)?;
        let command_id = wakeup_command_id(schedule_id, wakeup.occurrence_at());
        let store = PreparedStore {
            event_store: &self.event_store,
            journal: &self.journal,
            command_id,
        };
        if let Some(entry) = self.journal.load(command_id, schedule_id).await? {
            return store.recover(&entry, schedule_id).await.map(recorded);
        }
        let recorded_at = DateTime::<Utc>::from(self.clock.system_time());
        let command = RecordScheduleOccurrence::new(schedule_id.clone(), wakeup.occurrence_at(), recorded_at);
        match DeciderRuntime::new(&store, Native)
            .execute(&command)
            .with_command_id(command_id)
            .await
        {
            Ok(result) => Ok(RRuleWakeupOutcome::Recorded {
                stream_position: result.stream_position,
            }),
            Err(CommandError::Store(StoreError::Append(source))) => Err(source),
            Err(error) => {
                if matches!(
                    error,
                    CommandError::Decision(DecisionError::Rejected(_) | DecisionError::Terminal { .. })
                ) && let Some(entry) = self.journal.load(command_id, schedule_id).await?
                {
                    return store.recover(&entry, schedule_id).await.map(recorded);
                }
                match error {
                    CommandError::Decision(DecisionError::Terminal { reason, .. }) => {
                        Ok(wakeup_outcome_from_terminal(reason))
                    }
                    CommandError::Decision(DecisionError::Rejected(source)) => {
                        wakeup_outcome_from_rejection(source).map_err(DurableWakeupError::Wakeup)
                    }
                    other => Err(DurableWakeupError::Wakeup(command_error(other))),
                }
            }
        }
    }
}

fn recorded(response: AppendStreamResponse) -> RRuleWakeupOutcome {
    RRuleWakeupOutcome::Recorded {
        stream_position: response.stream_position,
    }
}

struct PreparedStore<'a, E, J> {
    event_store: &'a E,
    journal: &'a J,
    command_id: CommandId,
}

impl<E, J> PreparedStore<'_, E, J>
where
    E: StreamRead<ScheduleId> + StreamAppend<ScheduleId>,
    J: WakeupAppendJournal,
{
    async fn recover(
        &self,
        entry: &WakeupJournalEntry,
        schedule_id: &ScheduleId,
    ) -> Result<AppendStreamResponse, DurableWakeupError> {
        let original = entry.prepared().request();
        if entry.prepared().command_id() != self.command_id || original.stream_id != schedule_id {
            return Err(WakeupJournalError::InvalidRecord.into());
        }
        let recovered = if entry.confirmed().is_some() {
            recover_append(&ReadOnlyConfirmed(self.event_store), &original)
                .await
                .map_err(|source| match source {
                    error @ AppendRecoveryError::Read(_) => DurableWakeupError::Unresolved(Box::new(error)),
                    other => DurableWakeupError::RequiresReview(Box::new(other)),
                })?
        } else {
            recover_append(self.event_store, &original)
                .await
                .map_err(|source| match source {
                    error @ (AppendRecoveryError::Read(_) | AppendRecoveryError::Unconfirmed(_)) => {
                        DurableWakeupError::Unresolved(Box::new(error))
                    }
                    other => DurableWakeupError::RequiresReview(Box::new(other)),
                })?
        };
        if entry
            .confirmed()
            .is_some_and(|position| position != recovered.stream_position)
        {
            return Err(WakeupJournalError::InconsistentReceipt.into());
        }
        let confirmed = self.journal.confirm(entry, recovered.stream_position).await?;
        if confirmed.prepared() != entry.prepared() || confirmed.confirmed() != Some(recovered.stream_position) {
            return Err(WakeupJournalError::InconsistentReceipt.into());
        }
        Ok(recovered)
    }
}

impl<E, J> StreamRead<ScheduleId> for PreparedStore<'_, E, J>
where
    E: StreamRead<ScheduleId>,
    J: WakeupAppendJournal,
{
    type Error = E::Error;
    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        self.event_store.read_stream(request).await
    }
}

impl<E, J> StreamAppend<ScheduleId> for PreparedStore<'_, E, J>
where
    E: StreamRead<ScheduleId> + StreamAppend<ScheduleId>,
    J: WakeupAppendJournal,
{
    type Error = DurableWakeupError;
    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        let prepared = PreparedWakeup::from_request(self.command_id, &request)?;
        let entry = self.journal.prepare(prepared).await?;
        self.recover(&entry, request.stream_id).await
    }
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

struct ReadOnlyConfirmed<'a, E>(&'a E);

impl<E: StreamRead<ScheduleId>> StreamRead<ScheduleId> for ReadOnlyConfirmed<'_, E> {
    type Error = E::Error;
    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        self.0.read_stream(request).await
    }
}

impl<E: StreamRead<ScheduleId>> StreamAppend<ScheduleId> for ReadOnlyConfirmed<'_, E> {
    type Error = WakeupJournalError;
    async fn append_stream(&self, _: AppendStreamRequest<'_, ScheduleId>) -> Result<AppendStreamResponse, Self::Error> {
        Err(WakeupJournalError::InconsistentReceipt)
    }
}
