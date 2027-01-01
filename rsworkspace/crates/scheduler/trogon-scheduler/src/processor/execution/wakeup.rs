use std::convert::Infallible;
use std::time::Duration;

use async_nats::jetstream::consumer::pull;
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, ReplayPolicy};
use chrono::{DateTime, Utc};
use trogon_decider_runtime::{
    CommandError, CommandId, DeciderRuntime, DecisionError, Native, StoreError, StreamAppend, StreamPosition,
    StreamRead,
};
use trogon_std::time::{EpochClock, SystemClock};

use crate::commands::domain::ScheduleId;
use crate::commands::{OccurrenceState, OccurrenceStateError, RecordScheduleOccurrence, RecordScheduleOccurrenceError};
use crate::constants::{RRULE_WAKEUP_COMMAND_NAMESPACE, RRULE_WAKEUP_CONSUMER, RRULE_WAKEUP_FILTER};
use crate::processor::execution::reconciliation::{RRuleWakeupPayload, RRuleWakeupPayloadDecodeError, ScheduleSubject};
use trogonai_scheduler_proto::ScheduleEventPayloadError;

mod durable;
pub mod journal;
pub use durable::{DurableRRuleWakeupProcessor, DurableWakeupError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RRuleWakeupObsoleteReason {
    Missing,
    Deleted,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RRuleWakeupOutcome {
    Recorded { stream_position: StreamPosition },
    DuplicateStale,
    Obsolete { reason: RRuleWakeupObsoleteReason },
}

#[derive(Debug, thiserror::Error)]
pub enum RRuleWakeupError {
    #[error("RRULE wakeup payload is invalid: {source}")]
    Payload {
        #[from]
        source: RRuleWakeupPayloadDecodeError,
    },
    #[error("RRULE wakeup subject '{actual}' does not match expected subject '{expected}'")]
    SubjectMismatch {
        expected: ScheduleSubject,
        actual: RRuleWakeupSubjectInput,
    },
    #[error("RRULE wakeup command was rejected: {source}")]
    CommandRejected {
        #[source]
        source: RecordScheduleOccurrenceError,
    },
    #[error("RRULE wakeup command failed permanently: {source}")]
    CommandPermanent {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("RRULE wakeup command failed transiently: {source}")]
    CommandTransient {
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl RRuleWakeupError {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::CommandTransient { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RRuleWakeupSubjectInput(String);

impl RRuleWakeupSubjectInput {
    fn new(subject: impl Into<String>) -> Self {
        Self(subject.into())
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RRuleWakeupSubjectInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct RRuleWakeupProcessor<E, C = SystemClock> {
    event_store: E,
    clock: C,
}

impl<E> RRuleWakeupProcessor<E, SystemClock> {
    pub fn new(event_store: E) -> Self {
        Self::with_clock(event_store, SystemClock)
    }
}

impl<E, C> RRuleWakeupProcessor<E, C> {
    pub fn with_clock(event_store: E, clock: C) -> Self {
        Self { event_store, clock }
    }
}

impl<E, C> RRuleWakeupProcessor<E, C>
where
    E: StreamRead<ScheduleId> + StreamAppend<ScheduleId>,
    <E as StreamRead<ScheduleId>>::Error: std::error::Error + Send + Sync + 'static,
    <E as StreamAppend<ScheduleId>>::Error: std::error::Error + Send + Sync + 'static,
    C: EpochClock,
{
    pub async fn process(&self, subject: &str, payload: &[u8]) -> Result<RRuleWakeupOutcome, RRuleWakeupError> {
        let subject = RRuleWakeupSubjectInput::new(subject);
        let wakeup = RRuleWakeupPayload::decode(payload)?;
        let schedule_id = wakeup.schedule_id().clone();
        let occurrence_at = wakeup.occurrence_at();
        ensure_subject_matches_payload(&subject, &schedule_id)?;

        let recorded_at = DateTime::<Utc>::from(self.clock.system_time());
        let command_id = wakeup_command_id(&schedule_id, occurrence_at);
        let command = RecordScheduleOccurrence::new(schedule_id, occurrence_at, recorded_at);
        match DeciderRuntime::new(&self.event_store, Native)
            .execute(&command)
            .with_command_id(command_id)
            .await
        {
            Ok(result) => Ok(RRuleWakeupOutcome::Recorded {
                stream_position: result.stream_position,
            }),
            Err(CommandError::Decision(DecisionError::Terminal { reason, .. })) => {
                Ok(wakeup_outcome_from_terminal(reason))
            }
            Err(CommandError::Decision(DecisionError::Rejected(source))) => wakeup_outcome_from_rejection(source),
            Err(error) => Err(command_error(error)),
        }
    }
}

/// Names the command a wakeup raises after the occurrence it fires for.
///
/// The consumer acks explicitly with `max_deliver: -1`, so a wakeup whose append landed but whose
/// ack did not comes back and decides again. Both attempts derive the same id here, so both derive
/// the same event ids and the store's deduplication window drops the second append. The attempts
/// do not agree on `recorded_at` (each reads the clock), and that is the point: deduplication keeps
/// whichever attempt won rather than recording the occurrence twice at two different times.
fn wakeup_command_id(schedule_id: &ScheduleId, occurrence_at: DateTime<Utc>) -> CommandId {
    let key = format!("{}/{}", schedule_id.storage_key(), occurrence_at.to_rfc3339());
    CommandId::derive(&RRULE_WAKEUP_COMMAND_NAMESPACE, key.as_bytes())
}

pub fn rrule_wakeup_consumer_config() -> pull::Config {
    pull::Config {
        durable_name: Some(RRULE_WAKEUP_CONSUMER.to_string()),
        description: Some("records fired wakeups into schedule event streams".to_string()),
        deliver_policy: DeliverPolicy::All,
        ack_policy: AckPolicy::Explicit,
        ack_wait: Duration::from_secs(120),
        max_deliver: -1,
        filter_subject: RRULE_WAKEUP_FILTER.to_string(),
        replay_policy: ReplayPolicy::Instant,
        max_waiting: 32,
        max_ack_pending: 256,
        max_batch: 64,
        max_expires: Duration::from_secs(5),
        backoff: Vec::new(),
        ..Default::default()
    }
}

fn ensure_subject_matches_payload(
    subject: &RRuleWakeupSubjectInput,
    schedule_id: &ScheduleId,
) -> Result<(), RRuleWakeupError> {
    let expected = ScheduleSubject::rrule_wakeup(schedule_id);
    if subject.as_str() == expected.as_str() {
        return Ok(());
    }

    Err(RRuleWakeupError::SubjectMismatch {
        expected,
        actual: subject.clone(),
    })
}

fn wakeup_outcome_from_terminal(reason: crate::ScheduleTerminalReason) -> RRuleWakeupOutcome {
    match reason {
        crate::ScheduleTerminalReason::Removed => RRuleWakeupOutcome::Obsolete {
            reason: RRuleWakeupObsoleteReason::Deleted,
        },
    }
}

fn wakeup_outcome_from_rejection(
    source: RecordScheduleOccurrenceError,
) -> Result<RRuleWakeupOutcome, RRuleWakeupError> {
    match source {
        RecordScheduleOccurrenceError::ScheduleNotFound { .. } => Ok(RRuleWakeupOutcome::Obsolete {
            reason: RRuleWakeupObsoleteReason::Missing,
        }),
        RecordScheduleOccurrenceError::OccurrenceAlreadyRecorded { .. }
        | RecordScheduleOccurrenceError::OccurrenceNotPending { .. } => Ok(RRuleWakeupOutcome::DuplicateStale),
        other => Err(RRuleWakeupError::CommandRejected { source: other }),
    }
}

type WakeupCommandError<ReadStreamError, AppendStreamError> = CommandError<
    RecordScheduleOccurrenceError,
    OccurrenceStateError,
    Infallible,
    ReadStreamError,
    AppendStreamError,
    ScheduleEventPayloadError,
    ScheduleEventPayloadError,
    ScheduleEventPayloadError,
    OccurrenceState,
>;

fn command_error<ReadStreamError, AppendStreamError>(
    error: WakeupCommandError<ReadStreamError, AppendStreamError>,
) -> RRuleWakeupError
where
    ReadStreamError: std::error::Error + Send + Sync + 'static,
    AppendStreamError: std::error::Error + Send + Sync + 'static,
{
    match error {
        CommandError::Store(StoreError::ReadStream(_) | StoreError::Append(_)) => RRuleWakeupError::CommandTransient {
            source: Box::new(error),
        },
        other => RRuleWakeupError::CommandPermanent {
            source: Box::new(other),
        },
    }
}

#[cfg(test)]
mod tests;
