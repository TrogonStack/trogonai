//! Admission decisions share the batch journal subject. Extend AdmissionEvent and
//! AdmissionState here for manifest acceptance, per-item readiness and completion.
//! Recovery must replay the attempt identity that acquired the manifest reservations.

use std::{collections::BTreeMap, convert::Infallible, sync::Arc};

use anyhow::{Context, Result};
use board_domain::reservation::{ClaimAction, ReservationError};
use buffa::Message;
use sha2::{Digest, Sha256};
use trogon_decider::{
    Active, Decider, Decision, EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck,
    WritePrecondition,
};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit, DecisionError, EventIdentity};
use trogonai_board_threads_proto::threads::v1::{
    BatchItemPlan, BatchItemPlanChunkRecorded, BatchThreadReady, TaskBatchManifest, TaskBatchReservationAttempt,
};

use super::constants::{ACCEPTED, CHUNK_BYTES, CREATED, RESERVATIONS_CANCELLED, RESERVATIONS_STARTED};
use super::manifest::decode_manifest;
use crate::{
    Family, Store,
    reservation::{Reserved, message_identity, thread_identity},
};

#[derive(Clone, Debug, PartialEq)]
enum AdmissionEvent {
    Started(TaskBatchReservationAttempt),
    Cancelled(TaskBatchReservationAttempt),
    Accepted(TaskBatchManifest),
    Ready(BatchThreadReady),
    Chunk(BatchItemPlanChunkRecorded),
    Completed(TaskBatchManifest),
}

impl EventIdentity for AdmissionEvent {}

impl EventType for AdmissionEvent {
    type Error = Infallible;
    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(match self {
            Self::Started(_) => RESERVATIONS_STARTED,
            Self::Cancelled(_) => RESERVATIONS_CANCELLED,
            Self::Accepted(_) => ACCEPTED,
            Self::Chunk(_) => super::constants::CHUNK,
            Self::Ready(_) => super::constants::READY,
            Self::Completed(_) => CREATED,
        })
    }
}
impl EventEncode for AdmissionEvent {
    type Error = Infallible;
    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(match self {
            Self::Started(attempt) | Self::Cancelled(attempt) => attempt.encode_to_vec(),
            Self::Accepted(manifest) | Self::Completed(manifest) => manifest.encode_to_vec(),
            Self::Ready(ready) => ready.encode_to_vec(),
            Self::Chunk(chunk) => chunk.encode_to_vec(),
        })
    }
}
#[derive(Debug, thiserror::Error)]
pub(super) enum BatchDecodeError {
    #[error(transparent)]
    Attempt(#[from] buffa::DecodeError),
    #[error(transparent)]
    Manifest(#[from] anyhow::Error),
}

impl EventDecode for AdmissionEvent {
    type Error = BatchDecodeError;
    fn decode(data: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let event = match data.event_type {
            RESERVATIONS_STARTED => Self::Started(TaskBatchReservationAttempt::decode_from_slice(data.payload)?),
            RESERVATIONS_CANCELLED => Self::Cancelled(TaskBatchReservationAttempt::decode_from_slice(data.payload)?),
            super::constants::CHUNK => Self::Chunk(BatchItemPlanChunkRecorded::decode_from_slice(data.payload)?),
            super::constants::READY => Self::Ready(BatchThreadReady::decode_from_slice(data.payload)?),
            CREATED => Self::Completed(decode_manifest(data.payload)?),
            ACCEPTED => Self::Accepted(decode_manifest(data.payload)?),
            _ => return Ok(None),
        };
        Ok(Some(event))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct TaskBatchAdmissionOutcome {
    manifest: Arc<TaskBatchManifest>,
}

#[derive(Clone)]
enum BatchProgress {
    Accepted(Arc<TaskBatchManifest>),
    Completed(TaskBatchAdmissionOutcome),
}

#[derive(Default, Clone)]
pub(super) struct AdmissionState {
    current: Option<TaskBatchReservationAttempt>,
    cancelled: BTreeMap<String, TaskBatchReservationAttempt>,
    progress: Option<BatchProgress>,
    chunks: Vec<Vec<u8>>,
    ready: usize,
}

impl AdmissionState {
    fn accepted(&self) -> Option<&TaskBatchManifest> {
        match self.progress.as_ref()? {
            BatchProgress::Accepted(manifest) => Some(manifest),
            BatchProgress::Completed(outcome) => Some(&outcome.manifest),
        }
    }
}

impl trogon_decider::StateSnapshot for AdmissionState {
    type Payload = Self;
}

impl AsRef<Self> for AdmissionState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider_runtime::SnapshotType for AdmissionState {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<trogon_decider_runtime::SnapshotTypeName, Self::Error> {
        trogon_decider_runtime::SnapshotTypeName::new("board.batch.admission")
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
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
    #[error("invalid batch item plan")]
    InvalidPlan,
    #[error("batch accepted")]
    Accepted,
}

pub(super) fn same_attempt(held: &TaskBatchManifest, accepted: &TaskBatchManifest) -> bool {
    held.channel == accepted.channel
        && held.request == accepted.request
        && held.thread_ids == accepted.thread_ids
        && held.reservation_attempt_id == accepted.reservation_attempt_id
}

pub(super) fn resolve_plan(
    manifest: &TaskBatchManifest,
    chunks: &[Vec<u8>],
) -> Result<BatchItemPlan, BatchAdmissionError> {
    let plan = if let Some(count) = manifest.chunk_count {
        if count == 0 || count as usize != chunks.len() || !manifest.items.is_empty() {
            return Err(BatchAdmissionError::InvalidPlan);
        }
        let bytes = chunks.concat();
        if manifest.plan_digest.as_deref() != Some(Sha256::digest(&bytes).as_slice()) {
            return Err(BatchAdmissionError::InvalidPlan);
        }
        BatchItemPlan::decode_from_slice(&bytes).map_err(|_| BatchAdmissionError::InvalidPlan)?
    } else {
        if !chunks.is_empty() || manifest.plan_digest.is_some() {
            return Err(BatchAdmissionError::InvalidPlan);
        }
        BatchItemPlan {
            items: manifest.items.clone(),
        }
    };
    if plan.items.iter().map(|i| &i.thread_id).ne(manifest.thread_ids.iter()) {
        return Err(BatchAdmissionError::InvalidPlan);
    }
    Ok(plan)
}

impl Evolve<AdmissionEvent> for AdmissionState {
    type Error = BatchAdmissionError;
    fn evolve(mut self, event: &AdmissionEvent) -> Result<Self, Self::Error> {
        match event {
            AdmissionEvent::Started(attempt) => {
                if self.current.is_some() || self.progress.is_some() || self.cancelled.contains_key(&attempt.attempt_id)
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
                self.chunks.clear();
                self.cancelled.insert(attempt.attempt_id.clone(), attempt.clone());
            }
            AdmissionEvent::Chunk(chunk) => {
                #[cfg(all(test, feature = "test-support"))]
                let _ = super::test_hook::CHUNK_EVOLUTIONS.try_with(|count| count.set(count.get() + 1));
                if !self.current.as_ref().is_some_and(|a| a.attempt_id == chunk.attempt_id)
                    || self.chunks.len() != chunk.index as usize
                {
                    return Err(BatchAdmissionError::InvalidPlan);
                }
                self.chunks.push(chunk.plan_fragment.clone());
            }
            AdmissionEvent::Ready(ready) => {
                #[cfg(all(test, feature = "test-support"))]
                let _ = super::test_hook::READY_EVOLUTIONS.try_with(|count| count.set(count.get() + 1));
                if self.ready != ready.index as usize
                    || self.accepted().and_then(|m| m.thread_ids.get(self.ready)) != Some(&ready.thread)
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                self.ready += 1;
            }
            AdmissionEvent::Completed(manifest) => {
                self.progress = Some(BatchProgress::Completed(TaskBatchAdmissionOutcome {
                    manifest: Arc::new(manifest.clone()),
                }));
            }
            AdmissionEvent::Accepted(manifest) => {
                if self
                    .current
                    .as_ref()
                    .is_some_and(|a| !same_attempt(&a.manifest, manifest))
                    || self.accepted().is_some_and(|a| a != manifest)
                    || manifest
                        .reservation_attempt_id
                        .as_ref()
                        .is_some_and(|id| self.cancelled.contains_key(id))
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                self.progress
                    .get_or_insert_with(|| BatchProgress::Accepted(Arc::new(manifest.clone())));
                self.current = None;
                self.chunks.clear();
            }
        }
        Ok(self)
    }
}

impl Terminal for AdmissionState {
    type Outcome = TaskBatchAdmissionOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        match state.progress.as_ref()? {
            BatchProgress::Completed(outcome) => Some(outcome.clone()),
            BatchProgress::Accepted(_) => None,
        }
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
    fn decide(state: Active<AdmissionState>, command: &Self) -> Result<Decision<Self>, BatchAdmissionError> {
        match &command.event {
            AdmissionEvent::Chunk(chunk) => {
                if !state.current.as_ref().is_some_and(|a| a.attempt_id == chunk.attempt_id) {
                    return Err(BatchAdmissionError::Cancelled);
                }
                if state.chunks.get(chunk.index as usize) == Some(&chunk.plan_fragment) {
                    return Err(BatchAdmissionError::AlreadyRecorded);
                }
                if chunk.index as usize != state.chunks.len()
                    || chunk.plan_fragment.is_empty()
                    || chunk.plan_fragment.len() > CHUNK_BYTES
                {
                    return Err(BatchAdmissionError::InvalidPlan);
                }
                return Ok(Decision::event(command.event.clone()));
            }
            AdmissionEvent::Accepted(manifest) if state.progress.is_none() => {
                if manifest
                    .reservation_attempt_id
                    .as_ref()
                    .is_some_and(|id| state.cancelled.contains_key(id))
                {
                    return Err(BatchAdmissionError::Cancelled);
                }
                resolve_plan(manifest, &state.chunks)?;
                if !state
                    .current
                    .as_ref()
                    .is_some_and(|a| same_attempt(&a.manifest, manifest))
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                return Ok(Decision::event(command.event.clone()));
            }
            AdmissionEvent::Ready(ready) => {
                if state.accepted().and_then(|m| m.thread_ids.get(ready.index as usize)) != Some(&ready.thread) {
                    return Err(BatchAdmissionError::Conflict);
                }
                if (ready.index as usize) < state.ready {
                    return Err(BatchAdmissionError::AlreadyRecorded);
                }
                if ready.index as usize != state.ready {
                    return Err(BatchAdmissionError::Conflict);
                }
                return Ok(Decision::event(command.event.clone()));
            }
            AdmissionEvent::Completed(manifest) => {
                let accepted = state.accepted().ok_or(BatchAdmissionError::Conflict)?;
                if !same_attempt(accepted, manifest)
                    || accepted.items != manifest.items
                    || accepted.chunk_count != manifest.chunk_count
                    || accepted.plan_digest != manifest.plan_digest
                    || ((!accepted.items.is_empty() || accepted.chunk_count.is_some())
                        && state.ready != accepted.thread_ids.len())
                {
                    return Err(BatchAdmissionError::Conflict);
                }
                return Ok(Decision::event(command.event.clone()));
            }
            _ => {}
        }
        if state.progress.is_some() {
            return Err(BatchAdmissionError::Accepted);
        }
        let attempt = match &command.event {
            AdmissionEvent::Started(attempt) | AdmissionEvent::Cancelled(attempt) => attempt,
            _ => return Err(BatchAdmissionError::Conflict),
        };
        // A start names its full plan digest, so a retry can match a partial chunk sequence to its plan.
        if matches!(command.event, AdmissionEvent::Started(_)) && attempt.manifest.plan_digest.is_none() {
            return Err(BatchAdmissionError::InvalidPlan);
        }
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
    pub(super) async fn accept_batch_manifest(
        &self,
        board: &str,
        subject: &str,
        manifest: &TaskBatchManifest,
    ) -> Result<()> {
        let actor = manifest.items.first().context("empty batch plan")?.actor.as_str();
        let mut manifest = manifest.clone();
        // Each write leaves its verified state here, so the next write reads only newer records.
        let verified = crate::state_cache::StateCache::default();
        if manifest.encode_to_vec().len() > CHUNK_BYTES {
            let bytes = BatchItemPlan {
                items: std::mem::take(&mut manifest.items),
            }
            .encode_to_vec();
            let attempt_id = manifest
                .reservation_attempt_id
                .as_deref()
                .context("missing batch attempt")?;
            let chunks = bytes.chunks(CHUNK_BYTES);
            manifest.chunk_count = Some(chunks.len().try_into()?);
            manifest.plan_digest = Some(Sha256::digest(&bytes).to_vec());
            for (index, fragment) in chunks.enumerate() {
                let chunk = BatchItemPlanChunkRecorded {
                    attempt_id: attempt_id.into(),
                    index: index.try_into()?,
                    plan_fragment: fragment.to_vec(),
                };
                self.record_batch_event(board, subject, AdmissionEvent::Chunk(chunk), None, None, &verified)
                    .await?;
                #[cfg(all(test, feature = "test-support"))]
                anyhow::ensure!(
                    !super::test_hook::CRASH_AFTER_CHUNK
                        .try_with(|k| *k == index + 1)
                        .unwrap_or(false),
                    "interrupted after batch plan chunk"
                );
            }
        }
        self.record_batch_event(
            board,
            subject,
            AdmissionEvent::Accepted(manifest),
            None,
            Some(actor),
            &verified,
        )
        .await
    }
    pub(super) async fn ready_batch_thread(
        &self,
        board: &str,
        subject: &str,
        ready: BatchThreadReady,
        progress: &crate::state_cache::StateCache<AdmissionState>,
    ) -> Result<()> {
        self.record_batch_event(board, subject, AdmissionEvent::Ready(ready), None, None, progress)
            .await
    }
    pub(super) async fn complete_batch_manifest(
        &self,
        board: &str,
        subject: &str,
        manifest: TaskBatchManifest,
    ) -> Result<()> {
        self.record_batch_attempt(board, subject, AdmissionEvent::Completed(manifest), None)
            .await
    }
    async fn record_batch_attempt(
        &self,
        board: &str,
        subject: &str,
        event: AdmissionEvent,
        cancellation: Option<Cancellation>,
    ) -> Result<()> {
        self.record_batch_event(board, subject, event, cancellation, None, &Default::default())
            .await
    }
    async fn record_batch_event(
        &self,
        board: &str,
        subject: &str,
        event: AdmissionEvent,
        cancellation: Option<Cancellation>,
        actor: Option<&str>,
        progress: &crate::state_cache::StateCache<AdmissionState>,
    ) -> Result<()> {
        let key = subject.rsplit_once('.').context("invalid task batch subject")?.1;
        let adapter = self.aggregate(board, Family::TaskBatch)?;
        let mut headers = vec![("board", board)];
        if let Some(actor) = actor {
            headers.push(("actor", actor));
        }
        let headers = trogon_decider_runtime::Headers::from_entries(headers)?;
        let command = RecordAttempt {
            key,
            event,
            cancellation,
        };
        match CommandExecution::new(&adapter, &command)
            .with_snapshot(trogon_decider_runtime::Snapshots::new(
                progress,
                trogon_decider_runtime::SnapshotCadence::Never,
            ))
            .with_task_runtime(trogon_decider_runtime::TokioSnapshotTaskScheduler)
            .with_headers(headers)
            .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
            .execute()
            .await
        {
            Ok(result) => {
                progress.put(key, result.stream_position.as_u64(), std::sync::Arc::new(result.state));
                Ok(())
            }
            Err(CommandError::Decision(DecisionError::Terminal(TaskBatchAdmissionOutcome { manifest }))) => {
                match &command.event {
                    AdmissionEvent::Completed(_) => Ok(()),
                    AdmissionEvent::Ready(ready)
                        if manifest.thread_ids.get(ready.index as usize) == Some(&ready.thread) =>
                    {
                        Ok(())
                    }
                    AdmissionEvent::Ready(_) => Err(BatchAdmissionError::Conflict.into()),
                    AdmissionEvent::Chunk(_) => Err(BatchAdmissionError::Cancelled.into()),
                    AdmissionEvent::Started(_) | AdmissionEvent::Cancelled(_) | AdmissionEvent::Accepted(_) => {
                        Err(BatchAdmissionError::Accepted.into())
                    }
                }
            }
            Err(CommandError::Decision(DecisionError::Rejected(BatchAdmissionError::AlreadyRecorded))) => Ok(()),
            Err(CommandError::Decision(DecisionError::Rejected(error))) => Err(error.into()),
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
            for (identity, native_owner) in [
                (thread_identity(thread)?, format!("{board}/{thread}")),
                (message_identity(thread)?, thread.clone()),
            ] {
                match self
                    .transfer_claim(board, &identity, &native_owner, &owner, action)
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

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "test-support"))]
mod chunk_write_tests;
