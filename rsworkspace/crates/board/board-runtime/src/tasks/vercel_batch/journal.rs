use crate::issues::admission::history::RootOwner;
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::reservation::ClaimAction;
use board_domain::thread::{ThreadError, ThreadState};
use board_domain::{board::ChannelPath, thread::ThreadEvent};
use buffa::Message;
use trogon_decider::{Decider, Decision, EventEncode, EventType, Events, WritePrecondition};
use trogon_decider_nats::{CheckpointSequence, ProjectionCheckpointStore, TROGON_EVENT_TYPE};
use trogon_decider_runtime::{CommandExecution, Headers};
use trogonai_proto::board::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use super::{VercelBatchReceipt, admission::Cancellation, manifest::decode_manifest};
use crate::{Store, board_id, lookup_index::Checkpoint, tasks::TaskQueue, thread_id};

use super::constants::{
    ACCEPTED, CHUNK, CREATED, READY, RESERVATIONS_CANCELLED, RESERVATIONS_STARTED, STAGED_THREAD_EVENT,
};

pub(super) struct BatchDecision {
    pub(super) manifest: TaskBatchManifest,
    actor: String,
    sequence: u64,
    complete: bool,
    ready: usize,
}

struct ApplyLegacyBatchPrefix<'a> {
    batch: &'a str,
    index: usize,
    thread: &'a str,
    events: &'a [ThreadEvent],
}

#[derive(Debug, thiserror::Error)]
#[error("legacy batch {batch} item {index} conflicts with the stored thread prefix")]
struct LegacyBatchPrefixConflictError {
    batch: String,
    index: usize,
}

impl Decider for ApplyLegacyBatchPrefix<'_> {
    type State = ThreadState;
    type StreamId = str;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;
    fn stream_id(&self) -> &str {
        self.thread
    }
    fn decide(state: &ThreadState, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.root().is_some() {
            return Err(ThreadError::ThreadExists);
        }
        Ok(Decision::events(
            Events::from_vec(command.events.to_vec()).ok_or(ThreadError::NoChange)?,
        ))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct InvalidBatchJournalError(&'static str);

fn is_permanent_batch_failure(error: &anyhow::Error) -> bool {
    error.is::<InvalidBatchJournalError>()
        || error.chain().any(|cause| {
            cause.is::<InvalidBatchJournalError>()
                || cause.is::<super::admission::BatchDecodeError>()
                || cause.is::<LegacyBatchPrefixConflictError>()
                || cause.is::<crate::InvalidRequestError>()
                || matches!(
                    cause.downcast_ref::<super::admission::BatchAdmissionError>(),
                    Some(super::admission::BatchAdmissionError::InvalidPlan)
                )
                || matches!(
                    cause.downcast_ref::<ThreadError>(),
                    Some(ThreadError::Deleted | ThreadError::ThreadExists | ThreadError::KeyConflict)
                )
        })
}

impl Store {
    pub(super) async fn batch_attempt(&self, subject: &str) -> Result<Option<(TaskBatchReservationAttempt, bool)>> {
        let record = match self.stream().get_last_raw_message_by_subject(subject).await {
            Ok(record) => record,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let kind = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context(InvalidBatchJournalError("missing batch event type"))?
            .as_str();
        match kind {
            RESERVATIONS_STARTED | RESERVATIONS_CANCELLED => Ok(Some((
                TaskBatchReservationAttempt::decode_from_slice(&record.payload)
                    .context(InvalidBatchJournalError("invalid batch event payload"))?,
                kind == RESERVATIONS_CANCELLED,
            ))),
            CHUNK => {
                let chunk =
                    trogonai_proto::board::threads::v1::BatchItemPlanChunkRecorded::decode_from_slice(&record.payload)
                        .context(InvalidBatchJournalError("invalid batch event payload"))?;
                let mut next = 1;
                while next < record.sequence {
                    let prior = self.stream().get_first_raw_message_by_subject(subject, next).await?;
                    next = prior.sequence + 1;
                    if prior
                        .headers
                        .get(TROGON_EVENT_TYPE)
                        .is_some_and(|v| v.as_str() == RESERVATIONS_STARTED)
                    {
                        let attempt = TaskBatchReservationAttempt::decode_from_slice(&prior.payload)
                            .context(InvalidBatchJournalError("invalid batch event payload"))?;
                        if attempt.attempt_id == chunk.attempt_id {
                            return Ok(Some((attempt, false)));
                        }
                    }
                }
                anyhow::bail!(InvalidBatchJournalError("missing chunk admission attempt"))
            }
            ACCEPTED | READY | CREATED => Ok(None),
            _ => anyhow::bail!(InvalidBatchJournalError("invalid task batch journal")),
        }
    }

    pub(super) async fn batch_decision(&self, subject: &str) -> Result<Option<BatchDecision>> {
        let record = match self.stream().get_last_raw_message_by_subject(subject).await {
            Ok(record) => record,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let kind = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context(InvalidBatchJournalError("missing batch decision type"))?
            .as_str();
        if matches!(kind, CHUNK | RESERVATIONS_STARTED | RESERVATIONS_CANCELLED) {
            return Ok(None);
        }
        let has_ready = kind == READY;
        let last_sequence = record.sequence;
        let mut record = record;
        if has_ready {
            let mut next = 1;
            loop {
                ensure!(
                    next <= last_sequence,
                    InvalidBatchJournalError("missing batch acceptance")
                );
                record = self.stream().get_first_raw_message_by_subject(subject, next).await?;
                if record
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .is_some_and(|v| v.as_str() == ACCEPTED)
                {
                    break;
                }
                next = record.sequence + 1;
            }
        }
        let kind = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context(InvalidBatchJournalError("missing batch decision type"))?
            .as_str();
        ensure!(
            matches!(kind, ACCEPTED | CREATED),
            InvalidBatchJournalError("incomplete task batch journal")
        );
        let manifest =
            decode_manifest(kind, &record.payload).context(InvalidBatchJournalError("invalid batch event payload"))?;
        let mut ready = 0;
        let mut sequence = record.sequence;
        while sequence < last_sequence {
            let next = self
                .stream()
                .get_first_raw_message_by_subject(subject, sequence + 1)
                .await?;
            ensure!(
                next.headers
                    .get(TROGON_EVENT_TYPE)
                    .is_some_and(|value| value.as_str() == READY),
                InvalidBatchJournalError("unexpected event after acceptance")
            );
            let item = trogonai_proto::board::threads::v1::BatchThreadReady::decode_from_slice(&next.payload)
                .context(InvalidBatchJournalError("invalid readiness payload"))?;
            ensure!(
                item.index as usize == ready && manifest.thread_ids.get(ready) == Some(&item.thread),
                InvalidBatchJournalError("invalid readiness prefix")
            );
            ready += 1;
            sequence = next.sequence;
        }
        let actor = manifest
            .items
            .first()
            .map(|i| i.actor.clone())
            .or_else(|| record.headers.get("Trogon-Header-actor").map(|a| a.as_str().to_owned()))
            .unwrap_or_default();
        Ok(Some(BatchDecision {
            manifest,
            actor,
            sequence: record.sequence,
            complete: kind == CREATED,
            ready,
        }))
    }

    pub(super) async fn finish_batch(&self, board: &str, subject: &str) -> Result<Option<VercelBatchReceipt>> {
        let Some(mut decision) = self.batch_decision(subject).await? else {
            return Ok(None);
        };
        let channel: ChannelPath = decision
            .manifest
            .channel
            .parse()
            .context(InvalidBatchJournalError("invalid batch channel"))?;
        if !decision.complete {
            let ensure_channel = async {
                if !self.board_state(board).await?.channels().contains(&channel) {
                    self.record_channel(board, channel.clone(), &decision.actor).await?;
                }
                anyhow::Ok(())
            };
            if !decision.manifest.items.is_empty() || decision.manifest.chunk_count.is_some() {
                let mut fragments = Vec::new();
                if decision.manifest.chunk_count.is_some() {
                    let mut next = 1;
                    while next < decision.sequence {
                        let prior = self.stream().get_first_raw_message_by_subject(subject, next).await?;
                        next = prior.sequence + 1;
                        if prior
                            .headers
                            .get(TROGON_EVENT_TYPE)
                            .is_some_and(|v| v.as_str() == CHUNK)
                        {
                            let chunk =
                                trogonai_proto::board::threads::v1::BatchItemPlanChunkRecorded::decode_from_slice(
                                    &prior.payload,
                                )
                                .context(InvalidBatchJournalError("invalid batch event payload"))?;
                            if Some(&chunk.attempt_id) == decision.manifest.reservation_attempt_id.as_ref() {
                                ensure!(
                                    chunk.index as usize == fragments.len(),
                                    InvalidBatchJournalError("out of order batch item plan")
                                );
                                fragments.push(chunk.plan_fragment);
                            }
                        }
                    }
                }
                let plan = super::admission::resolve_plan(&decision.manifest, &fragments)?;
                ensure_channel.await?;
                let hash = subject
                    .rsplit_once('.')
                    .context(InvalidBatchJournalError("invalid batch subject"))?
                    .1;
                let progress = crate::state_cache::StateCache::default();
                for (index, item) in plan.items.iter().enumerate().skip(decision.ready) {
                    ensure!(
                        decision.manifest.thread_ids.get(index) == Some(&item.thread_id),
                        InvalidBatchJournalError("batch item identity mismatch")
                    );
                    let key = format!("board.task-batch.{hash}.{}", item.request_key);
                    let cmd = super::item_command(item, &decision.manifest.channel, Some(key.clone()));
                    if let Err(error) = Box::pin(self.execute_thread_command(
                        board,
                        &cmd,
                        None,
                        Some(&item.actor),
                        crate::connector_write::ConnectorWriteIds::default(),
                    ))
                    .await
                    {
                        if self.deletions.deleted(board, &item.thread_id).await? {
                            if self
                                .batch_decision(subject)
                                .await?
                                .is_some_and(|d| d.complete || d.ready > index)
                            {
                                continue;
                            }
                            // A deletion fence hides aggregate state, including the original command receipt.
                            let creation = ThreadState::default().decide(&cmd)?;
                            ensure!(
                                self.matches_thread_prefix(board, &item.thread_id, &creation).await?,
                                ThreadError::Deleted
                            );
                        } else {
                            let state = self.thread_state(board, &item.thread_id).await?;
                            if !state
                                .receipt(&item.actor, &key)
                                .is_some_and(|r| cmd.fingerprint().is_ok_and(|fp| fp.as_slice() == r.fingerprint))
                            {
                                return Err(error);
                            }
                        }
                    }
                    self.ready_batch_thread(
                        board,
                        subject,
                        trogonai_proto::board::threads::v1::BatchThreadReady {
                            index: index.try_into()?,
                            thread: item.thread_id.clone(),
                        },
                        &progress,
                    )
                    .await?;
                    #[cfg(all(test, feature = "test-support"))]
                    ensure!(
                        !super::test_hook::CRASH_AFTER_READY
                            .try_with(|k| *k == index + 1)
                            .unwrap_or(false),
                        "interrupted after batch thread ready"
                    );
                }
                self.finalize_batch_claims(board, subject, &decision, &[]).await?;
                self.complete_batch_manifest(board, subject, decision.manifest.clone())
                    .await?;
            } else {
                let events = self.batch_thread_events(subject, &decision).await?;
                ensure_channel.await?;
                let mut conflicts = Vec::new();
                for (index, thread) in decision.manifest.thread_ids.iter().enumerate() {
                    if decision.manifest.reservation_attempt_id.is_none()
                        && let Some((winner, conflict)) = self
                            .historical_root_decision(board, subject, index, thread, decision.sequence)
                            .await?
                    {
                        if winner != Some(RootOwner::Batch) {
                            decision.manifest.quarantined_item_indexes.push(index.try_into()?);
                            if winner == Some(RootOwner::Issue) {
                                self.materialize_historical_issue(board, thread).await?;
                            }
                        }
                        conflicts.push((winner, conflict));
                    }
                    self.backfill_batch_root(board, thread).await?;
                }
                let mut lost_roots = decision.manifest.quarantined_item_indexes.clone();
                let mut prefix_conflict = None;
                self.quarantine_batch_dependents(board, subject, &mut decision.manifest, &events)
                    .await?;
                for group in events.chunk_by(|a, b| a.thread_id == b.thread_id) {
                    let index = decision
                        .manifest
                        .thread_ids
                        .iter()
                        .position(|id| id == &group[0].thread_id)
                        .context(InvalidBatchJournalError("staged thread missing from manifest"))?;
                    let item_index = u32::try_from(index)?;
                    if decision.manifest.quarantined_item_indexes.contains(&item_index) {
                        continue;
                    }
                    if let Err(error) = self
                        .create_batch_thread(board, subject, index, &decision.actor, group)
                        .await
                    {
                        if !error.is::<LegacyBatchPrefixConflictError>() {
                            return Err(error);
                        }
                        lost_roots.push(item_index);
                        decision.manifest.quarantined_item_indexes.push(item_index);
                        self.quarantine_batch_dependents(board, subject, &mut decision.manifest, &events)
                            .await?;
                        prefix_conflict = Some(error);
                    }
                }
                self.finalize_batch_claims(board, subject, &decision, &lost_roots)
                    .await?;
                self.complete_batch_manifest(board, subject, decision.manifest.clone())
                    .await?;
                if let Some(error) = prefix_conflict {
                    return Err(error);
                }
                for (winner, conflict) in conflicts {
                    tracing::error!(board, ?winner, %conflict, "Quarantined historical root conflict");
                }
            }
        }
        Ok(Some(VercelBatchReceipt {
            channel,
            request: decision.manifest.request,
            threads: decision.manifest.thread_ids,
            quarantined_item_indexes: decision.manifest.quarantined_item_indexes,
        }))
    }

    async fn finalize_batch_claims(
        &self,
        board: &str,
        subject: &str,
        decision: &BatchDecision,
        lost_roots: &[u32],
    ) -> Result<()> {
        let mut next = 1;
        let mut pending = None;
        while next < decision.sequence {
            let record = self.stream().get_first_raw_message_by_subject(subject, next).await?;
            match record.headers.get(TROGON_EVENT_TYPE).map(|kind| kind.as_str()) {
                Some(RESERVATIONS_STARTED) => {
                    pending = Some(
                        TaskBatchReservationAttempt::decode_from_slice(&record.payload)
                            .context(InvalidBatchJournalError("invalid batch event payload"))?,
                    )
                }
                Some(RESERVATIONS_CANCELLED) => pending = None,
                _ => {}
            }
            next = record.sequence + 1;
        }
        if let Some(attempt) = pending {
            ensure!(
                super::admission::same_attempt(&attempt.manifest, &decision.manifest),
                InvalidBatchJournalError("accepted batch manifest differs from admission")
            );
            self.batch_claims(board, subject, &attempt, ClaimAction::Finalize)
                .await?;
        } else {
            let batch = format!("{subject}/accepted/{}", decision.sequence);
            for (index, thread) in decision.manifest.thread_ids.iter().enumerate() {
                if lost_roots.contains(&u32::try_from(index)?) {
                    continue;
                }
                for (identity, owner) in [
                    (
                        crate::reservation::thread_identity(thread)?,
                        format!("{board}/{thread}"),
                    ),
                    (crate::reservation::message_identity(thread)?, thread.clone()),
                ] {
                    self.transfer_claim(board, &identity, &owner, &batch, ClaimAction::Finalize, None)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn batch_thread_events(&self, subject: &str, decision: &BatchDecision) -> Result<Vec<ThreadEvent>> {
        let mut next = 1;
        let mut events = Vec::new();
        let mut threads = BTreeSet::new();
        let mut previous = None;
        while next < decision.sequence {
            let record = self.stream().get_first_raw_message_by_subject(subject, next).await?;
            if record.sequence == decision.sequence {
                break;
            }
            if record
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_some_and(|kind| matches!(kind.as_str(), RESERVATIONS_STARTED | RESERVATIONS_CANCELLED))
            {
                next = record.sequence + 1;
                continue;
            }
            ensure!(
                record.sequence < decision.sequence
                    && record
                        .headers
                        .get(TROGON_EVENT_TYPE)
                        .is_some_and(|v| v.as_str() == STAGED_THREAD_EVENT),
                InvalidBatchJournalError("invalid staged task event")
            );
            let event = ThreadEvent::decode_from_slice(&record.payload)
                .context(InvalidBatchJournalError("invalid batch event payload"))?;
            thread_id(&event.thread_id)?;
            ensure!(
                event.actor == decision.actor && event.channel == decision.manifest.channel,
                InvalidBatchJournalError("staged task scope mismatch")
            );
            if previous.as_ref() != Some(&event.thread_id) {
                ensure!(
                    threads.insert(event.thread_id.clone()),
                    InvalidBatchJournalError("noncontiguous staged task")
                );
                previous = Some(event.thread_id.clone());
            }
            next = record.sequence + 1;
            events.push(event);
        }
        ensure!(
            !threads.is_empty()
                && threads.len() == decision.manifest.thread_ids.len()
                && decision.manifest.thread_ids.iter().all(|id| threads.remove(id)),
            InvalidBatchJournalError("task batch manifest and staged events disagree")
        );
        Ok(events)
    }

    async fn create_batch_thread(
        &self,
        board: &str,
        batch: &str,
        index: usize,
        actor: &str,
        group: &[ThreadEvent],
    ) -> Result<()> {
        let thread = &group
            .first()
            .context(InvalidBatchJournalError("empty staged task"))?
            .thread_id;
        if self.deletions.deleted(board, thread).await? {
            ensure!(
                self.matches_thread_prefix(board, thread, group).await?,
                ThreadError::Deleted
            );
            return Ok(());
        }
        let command = ApplyLegacyBatchPrefix {
            batch,
            index,
            thread,
            events: group,
        };
        let adapter = self.aggregate(board, crate::Family::Thread)?;
        if let Err(error) = CommandExecution::new(&adapter, &command)
            .with_headers(Headers::from_entries([("actor", actor)])?)
            .execute()
            .await
        {
            if self.observe_thread(board, thread).await?.position.is_none() {
                return Err(error.into());
            }
        } else {
            return Ok(());
        }
        ensure!(
            self.matches_thread_prefix(board, thread, group).await?,
            LegacyBatchPrefixConflictError {
                batch: command.batch.into(),
                index: command.index
            }
        );
        Ok(())
    }

    async fn matches_thread_prefix(&self, board: &str, thread: &str, group: &[ThreadEvent]) -> Result<bool> {
        let subject = format!("trogonai.board.v1.events.{board}.thread.{thread}");
        let mut next = 1;
        for event in group {
            let record = match self.stream().get_first_raw_message_by_subject(&subject, next).await {
                Ok(record) => record,
                Err(e) if e.kind() == RawMessageErrorKind::NoMessageFound => {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
            let kind = event.event_type()?;
            if record.headers.get(TROGON_EVENT_TYPE).is_none_or(|v| v.as_str() != kind)
                || record.payload.as_ref() != EventEncode::encode(event)?
            {
                return Ok(false);
            }
            next = record.sequence + 1;
        }
        Ok(true)
    }
}

impl TaskQueue<'_> {
    // Unkeyed requests have no lookup endpoint. The maintenance cursor also finishes those
    // accepted batches if the process exits between acceptance and the last thread write.
    pub(in crate::tasks) async fn recover_vercel_batches(&self, board: &str) -> Result<()> {
        board_id(board)?;
        let checkpoint = Checkpoint {
            bucket: &self.needs,
            key: format!("batch-recovery.{board}"),
            replay_all: false,
        };
        let filter = format!("trogonai.board.v1.events.{board}.task_batch.*");
        let high = match self.store.stream().get_last_raw_message_by_subject(&filter).await {
            Ok(record) => record.sequence,
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let mut at = checkpoint.load().await?.as_u64();
        if at >= high {
            return Ok(());
        }
        let mut earliest_pending = None;
        while at < high {
            let record = match self
                .store
                .stream()
                .get_first_raw_message_by_subject(&filter, at + 1)
                .await
            {
                Ok(record) if record.sequence <= high => record,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            let advance = match self.recover_batch_record(board, &record).await {
                Ok(advance) => advance,
                Err(error) if is_permanent_batch_failure(&error) => {
                    tracing::error!(board, subject = %record.subject, sequence = record.sequence, %error, "Skipping invalid batch recovery record");
                    true
                }
                Err(error) => {
                    tracing::warn!(board, subject = %record.subject, sequence = record.sequence, %error, "Batch recovery will retry");
                    false
                }
            };
            if !advance {
                earliest_pending.get_or_insert(record.sequence);
            }
            at = record.sequence;
        }
        checkpoint
            .save(CheckpointSequence::new(
                earliest_pending.map_or(high, |sequence| sequence - 1),
            ))
            .await?;
        Ok(())
    }

    // A live admission attempt retains its checkpoint until it completes or expires.
    async fn recover_batch_record(
        &self,
        board: &str,
        record: &async_nats::jetstream::message::StreamMessage,
    ) -> Result<bool> {
        let kind = record
            .headers
            .get(TROGON_EVENT_TYPE)
            .context(InvalidBatchJournalError("missing batch event type"))?
            .as_str();
        if kind == ACCEPTED {
            self.store.finish_batch(board, record.subject.as_str()).await?;
        }
        if matches!(kind, RESERVATIONS_STARTED | RESERVATIONS_CANCELLED) {
            let attempt = TaskBatchReservationAttempt::decode_from_slice(&record.payload)
                .context(InvalidBatchJournalError("invalid batch event payload"))?;
            if kind == RESERVATIONS_CANCELLED {
                self.store
                    .batch_claims(board, record.subject.as_str(), &attempt, ClaimAction::Release)
                    .await?;
            } else if self
                .store
                .batch_attempt(record.subject.as_str())
                .await?
                .is_some_and(|(current, cancelled)| !cancelled && current == attempt)
            {
                let now = crate::clock::clock_ms()?;
                if now >= attempt.deadline_ms {
                    self.store
                        .cancel_batch_attempt(board, record.subject.as_str(), &attempt, Cancellation::ExpiredAt(now))
                        .await?;
                } else {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
