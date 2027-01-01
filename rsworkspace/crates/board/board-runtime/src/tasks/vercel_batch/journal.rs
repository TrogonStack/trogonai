use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::reservation::ClaimAction;
use board_domain::thread::{ThreadError, ThreadState, ThreadWrite};
use board_domain::{board::ChannelPath, thread::ThreadEvent};
use buffa::Message;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::{CheckpointSequence, ProjectionCheckpointStore, TROGON_EVENT_TYPE};
use trogonai_board_threads_proto::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use super::{VercelBatchReceipt, admission::Cancellation, manifest::decode_manifest};
use crate::{Store, board_id, lookup_index::Checkpoint, tasks::TaskQueue};

use super::constants::{ACCEPTED, CHUNK, CREATED, READY, RESERVATIONS_CANCELLED, RESERVATIONS_STARTED};

pub(super) struct BatchDecision {
    pub(super) manifest: TaskBatchManifest,
    actor: String,
    sequence: u64,
    complete: bool,
    ready: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct InvalidBatchJournalError(&'static str);

fn is_permanent_batch_failure(error: &anyhow::Error) -> bool {
    error.is::<InvalidBatchJournalError>()
        || error.chain().any(|cause| {
            cause.is::<InvalidBatchJournalError>()
                || cause.is::<super::admission::BatchDecodeError>()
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
                let chunk = trogonai_board_threads_proto::threads::v1::BatchItemPlanChunkRecorded::decode_from_slice(
                    &record.payload,
                )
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
            decode_manifest(&record.payload).context(InvalidBatchJournalError("invalid batch event payload"))?;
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
            let item = trogonai_board_threads_proto::threads::v1::BatchThreadReady::decode_from_slice(&next.payload)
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
        let Some(decision) = self.batch_decision(subject).await? else {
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
            ensure!(
                !decision.manifest.items.is_empty() || decision.manifest.chunk_count.is_some(),
                InvalidBatchJournalError("accepted batch lacks its item plan")
            );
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
                            trogonai_board_threads_proto::threads::v1::BatchItemPlanChunkRecorded::decode_from_slice(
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
                let write = ThreadWrite::new(&cmd, self.live_run_details)?;
                if let Err(error) = Box::pin(self.execute_thread_command(
                    board,
                    &write,
                    None,
                    Some(&item.actor),
                    crate::connector_write::ConnectorWriteIds::default(),
                ))
                .await
                {
                    if self
                        .deletions
                        .deleted(board, &crate::issues::issue_for_thread(&item.thread_id)?)
                        .await?
                    {
                        if self
                            .batch_decision(subject)
                            .await?
                            .is_some_and(|d| d.complete || d.ready > index)
                        {
                            continue;
                        }
                        // A deletion fence hides aggregate state, including the original command receipt.
                        let creation = ThreadState::default().decide(&write)?;
                        ensure!(
                            self.matches_thread_prefix(board, &item.thread_id, &creation).await?,
                            ThreadError::Deleted
                        );
                    } else {
                        let state = self.thread_state(board, &item.thread_id).await?;
                        if !state
                            .receipt(&item.actor, &key)
                            .is_some_and(|r| write.fingerprint().is_ok_and(|fp| fp.as_slice() == r.fingerprint))
                        {
                            return Err(error);
                        }
                    }
                }
                self.ready_batch_thread(
                    board,
                    subject,
                    trogonai_board_threads_proto::threads::v1::BatchThreadReady {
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
            self.finalize_batch_claims(board, subject, &decision).await?;
            self.complete_batch_manifest(board, subject, decision.manifest.clone())
                .await?;
        }
        Ok(Some(VercelBatchReceipt {
            channel,
            request: decision.manifest.request,
            threads: decision.manifest.thread_ids,
        }))
    }

    async fn finalize_batch_claims(&self, board: &str, subject: &str, decision: &BatchDecision) -> Result<()> {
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
        let attempt = pending.context(InvalidBatchJournalError("accepted batch lacks its reservation attempt"))?;
        ensure!(
            super::admission::same_attempt(&attempt.manifest, &decision.manifest),
            InvalidBatchJournalError("accepted batch manifest differs from admission")
        );
        self.batch_claims(board, subject, &attempt, ClaimAction::Finalize)
            .await?;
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
            let advance = match Box::pin(self.recover_batch_record(board, &record)).await {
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
            Box::pin(self.store.finish_batch(board, record.subject.as_str())).await?;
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
