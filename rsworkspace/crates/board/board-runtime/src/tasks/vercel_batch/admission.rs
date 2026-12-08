//! Admission decisions share the batch journal subject. Extend AdmissionEvent and
//! AdmissionState here for manifest acceptance, per-item readiness and completion.
//! Recovery must replay the attempt identity that acquired the manifest reservations.

use std::{collections::BTreeMap, convert::Infallible};

use anyhow::{Context, Result};
use board_domain::reservation::{ClaimAction, ReservationError};
use buffa::Message;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, EventIdentity};
use trogonai_proto::board::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use super::constants::{ACCEPTED, CREATED, RESERVATIONS_CANCELLED, RESERVATIONS_STARTED};
use super::manifest::decode_manifest;
use crate::{
    Family, Store,
    reservation::{Reserved, message_identity, thread_identity},
};

#[derive(Clone, Debug)]
enum AdmissionEvent {
    Started(TaskBatchReservationAttempt),
    Cancelled(TaskBatchReservationAttempt),
    Accepted(TaskBatchManifest),
}

impl EventIdentity for AdmissionEvent {}

impl EventType for AdmissionEvent {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Started(_) => RESERVATIONS_STARTED,
            Self::Cancelled(_) => RESERVATIONS_CANCELLED,
            Self::Accepted(_) => ACCEPTED,
        })
    }
}
impl EventEncode for AdmissionEvent {
    type Error = Infallible;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Started(attempt) | Self::Cancelled(attempt) => attempt.encode_to_vec(),
            Self::Accepted(manifest) => manifest.encode_to_vec(),
        })
    }
}
#[derive(Debug, thiserror::Error)]
enum BatchDecodeError {
    #[error(transparent)]
    Attempt(#[from] buffa::DecodeError),
    #[error(transparent)]
    Manifest(#[from] anyhow::Error),
}

impl EventDecode for AdmissionEvent {
    type Error = BatchDecodeError;
    fn decode(data: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let event = match data.event_type {
            RESERVATIONS_STARTED => Self::Started(TaskBatchReservationAttempt::decode_from_slice(data.payload)?),
            RESERVATIONS_CANCELLED => Self::Cancelled(TaskBatchReservationAttempt::decode_from_slice(data.payload)?),
            ACCEPTED | CREATED => Self::Accepted(decode_manifest(data.event_type, data.payload)?),
            _ => return Ok(EventDecodeOutcome::Skipped),
        };
        Ok(EventDecodeOutcome::Decoded(event))
    }
}

#[derive(Default)]
struct AdmissionState {
    current: Option<TaskBatchReservationAttempt>,
    cancelled: BTreeMap<String, TaskBatchReservationAttempt>,
    accepted: Option<TaskBatchManifest>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum BatchAdmissionError {
    #[error("batch reservation attempt cancelled")]
    Cancelled,
    #[error("batch reservation attempt does not match")]
    Conflict,
    #[error("batch reservation key taken")]
    Taken,
    #[error("batch reservation attempt already recorded")]
    AlreadyRecorded,
    #[error("batch admission deadline has not elapsed")]
    Live,
    #[error("batch accepted")]
    Accepted,
}

impl Evolve<AdmissionEvent> for AdmissionState {
    type Error = BatchAdmissionError;
    fn evolve(mut self, event: &AdmissionEvent) -> Result<Self, Self::Error> {
        match event {
            AdmissionEvent::Started(attempt) => {
                if self.current.is_some() || self.accepted.is_some() || self.cancelled.contains_key(&attempt.attempt_id)
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                self.current = Some(attempt.clone());
            }
            AdmissionEvent::Cancelled(attempt) => {
                if self.current.as_ref() != Some(attempt) {
                    return Err(BatchAdmissionError::Conflict);
                }
                self.current = None;
                self.cancelled.insert(attempt.attempt_id.clone(), attempt.clone());
            }
            AdmissionEvent::Accepted(manifest) => {
                if self
                    .current
                    .as_ref()
                    .is_some_and(|a| a.manifest.as_option() != Some(manifest))
                    || self.accepted.as_ref().is_some_and(|a| a != manifest)
                    || manifest
                        .reservation_attempt_id
                        .as_ref()
                        .is_some_and(|id| self.cancelled.contains_key(id))
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                self.accepted = Some(manifest.clone());
                self.current = None;
            }
        }
        Ok(self)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Cancellation {
    Rejected,
    ExpiredAt(u64),
}

struct RecordAttempt<'a> {
    key: &'a str,
    event: AdmissionEvent,
    cancellation: Option<Cancellation>,
}

impl Decider for RecordAttempt<'_> {
    type State = AdmissionState;
    type StreamId = str;
    type Event = AdmissionEvent;
    type DecideError = BatchAdmissionError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &str {
        self.key
    }
    fn decide(state: &AdmissionState, command: &Self) -> Result<Decision<Self>, BatchAdmissionError> {
        if state.accepted.is_some() {
            return Err(BatchAdmissionError::Accepted);
        }
        let attempt = match &command.event {
            AdmissionEvent::Started(attempt) | AdmissionEvent::Cancelled(attempt) => attempt,
            AdmissionEvent::Accepted(_) => return Err(BatchAdmissionError::Conflict),
        };
        if let Some(prior) = state.cancelled.get(&attempt.attempt_id) {
            if prior != attempt {
                return Err(BatchAdmissionError::Conflict);
            }
            return Err(match &command.event {
                AdmissionEvent::Cancelled(_) => BatchAdmissionError::AlreadyRecorded,
                _ => BatchAdmissionError::Cancelled,
            });
        }
        match (&state.current, &command.event) {
            (None, AdmissionEvent::Started(_)) => {}
            (Some(held), AdmissionEvent::Started(proposed)) if held == proposed => {
                return Err(BatchAdmissionError::AlreadyRecorded);
            }
            (Some(held), AdmissionEvent::Cancelled(proposed)) if held == proposed => {
                if matches!(command.cancellation, Some(Cancellation::ExpiredAt(now)) if now < held.deadline_ms) {
                    return Err(BatchAdmissionError::Live);
                }
            }
            _ => return Err(BatchAdmissionError::Conflict),
        }
        Ok(Decision::event(command.event.clone()))
    }
}

impl Store {
    async fn record_batch_attempt(
        &self,
        board: &str,
        subject: &str,
        event: AdmissionEvent,
        cancellation: Option<Cancellation>,
    ) -> Result<()> {
        let key = subject.rsplit_once('.').context("invalid task batch subject")?.1;
        let adapter = self.aggregate(board, Family::TaskBatch)?;
        let command = RecordAttempt {
            key,
            event,
            cancellation,
        };
        match CommandExecution::new(&adapter, &command)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(_) | Err(CommandError::Decide(BatchAdmissionError::AlreadyRecorded)) => Ok(()),
            Err(CommandError::Decide(error)) => Err(error.into()),
            Err(error) => Err(error.into()),
        }
    }
    pub(super) async fn start_batch_attempt(
        &self,
        board: &str,
        subject: &str,
        attempt: &TaskBatchReservationAttempt,
    ) -> Result<()> {
        self.record_batch_attempt(board, subject, AdmissionEvent::Started(attempt.clone()), None)
            .await
    }
    pub(super) async fn cancel_batch_attempt(
        &self,
        board: &str,
        subject: &str,
        attempt: &TaskBatchReservationAttempt,
        cancellation: Cancellation,
    ) -> Result<()> {
        match self
            .record_batch_attempt(
                board,
                subject,
                AdmissionEvent::Cancelled(attempt.clone()),
                Some(cancellation),
            )
            .await
        {
            Err(error)
                if matches!(
                    error.downcast_ref::<BatchAdmissionError>(),
                    Some(BatchAdmissionError::Accepted)
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
            Ok(()) => self.batch_claims(board, subject, attempt, ClaimAction::Release).await,
        }
    }
    pub(super) async fn batch_claims(
        &self,
        board: &str,
        subject: &str,
        attempt: &TaskBatchReservationAttempt,
        action: ClaimAction,
    ) -> Result<()> {
        let owner = format!("{subject}/{}", attempt.attempt_id);
        for thread in &attempt.manifest.thread_ids {
            if action == ClaimAction::Acquire {
                self.backfill_batch_root(board, thread).await?;
            }
            for (identity, native_owner) in [
                (thread_identity(thread)?, format!("{board}/{thread}")),
                (message_identity(thread)?, thread.clone()),
            ] {
                match self
                    .transfer_claim(board, &identity, &native_owner, &owner, action, None)
                    .await
                {
                    Ok(Reserved::Acquired | Reserved::Held) => {}
                    Ok(Reserved::Taken { .. }) => return Err(BatchAdmissionError::Taken.into()),
                    Err(error)
                        if matches!(
                            error.downcast_ref::<ReservationError>(),
                            Some(ReservationError::Cancelled)
                        ) =>
                    {
                        return Err(BatchAdmissionError::Cancelled.into());
                    }
                    Err(error) => return Err(error),
                }
                #[cfg(all(test, feature = "test-support"))]
                if action == ClaimAction::Acquire && super::test_hook::crash_after_claim() {
                    anyhow::bail!("simulated crash after reservation");
                }
            }
        }
        Ok(())
    }
}
