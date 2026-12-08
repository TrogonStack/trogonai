use crate::issues::admission::history::RootOwner;
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::reservation::ClaimAction;
use board_domain::{board::ChannelPath, thread::ThreadEvent};
use buffa::Message;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::{CheckpointSequence, ProjectionCheckpointStore, TROGON_EVENT_TYPE};
use trogonai_proto::board::threads::v1::{TaskBatchManifest, TaskBatchReservationAttempt};

use super::{VercelBatchReceipt, admission::Cancellation, manifest::decode_manifest};
use crate::{Store, batch::SubjectEvent, board_id, lookup_index::Checkpoint, tasks::TaskQueue, thread_id};

use super::constants::{ACCEPTED, CREATED, RESERVATIONS_CANCELLED, RESERVATIONS_STARTED, STAGED_THREAD_EVENT};

pub(super) struct BatchDecision {
    pub(super) manifest: TaskBatchManifest,
    actor: String,
    sequence: u64,
    complete: bool,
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
            .context("missing batch event type")?
            .as_str();
        match kind {
            RESERVATIONS_STARTED | RESERVATIONS_CANCELLED => Ok(Some((
                TaskBatchReservationAttempt::decode_from_slice(&record.payload)?,
                kind == RESERVATIONS_CANCELLED,
            ))),
            ACCEPTED | CREATED => Ok(None),
            _ => anyhow::bail!("invalid task batch journal"),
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
            .context("missing batch decision type")?
            .as_str();
        if matches!(kind, RESERVATIONS_STARTED | RESERVATIONS_CANCELLED) {
            return Ok(None);
        }
        ensure!(matches!(kind, ACCEPTED | CREATED), "incomplete task batch journal");
        Ok(Some(BatchDecision {
            manifest: decode_manifest(kind, &record.payload)?,
            actor: record
                .headers
                .get("Trogon-Header-actor")
                .context("missing batch actor")?
                .as_str()
                .to_owned(),
            sequence: record.sequence,
            complete: kind == CREATED,
        }))
    }

    pub(super) async fn finish_batch(&self, board: &str, subject: &str) -> Result<Option<VercelBatchReceipt>> {
        let Some(mut decision) = self.batch_decision(subject).await? else {
            return Ok(None);
        };
        let channel: ChannelPath = decision.manifest.channel.parse()?;
        if !decision.complete {
            let events = self.batch_thread_events(subject, &decision).await?;
            if !self.board_state(board).await?.channels().contains(&channel) {
                self.record_channel(board, channel.clone(), &decision.actor).await?;
            }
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
            let lost_roots = decision.manifest.quarantined_item_indexes.clone();
            self.quarantine_batch_dependents(board, subject, &mut decision.manifest, &events)
                .await?;
            for group in events.chunk_by(|a, b| a.thread_id == b.thread_id) {
                if !decision
                    .manifest
                    .quarantined_item_indexes
                    .iter()
                    .any(|&index| decision.manifest.thread_ids.get(index as usize) == Some(&group[0].thread_id))
                {
                    self.create_batch_thread(board, &decision.actor, group).await?;
                }
            }
            self.finalize_batch_claims(board, subject, &decision, &lost_roots)
                .await?;
            let complete = SubjectEvent::encoded(CREATED, decision.manifest.encode_to_vec());
            if !self
                .append_after_subject_sequence(subject, decision.sequence, &decision.actor, vec![complete])
                .await?
            {
                ensure!(
                    self.batch_decision(subject).await?.is_some_and(|d| d.complete),
                    "task batch completion conflict"
                );
            } else {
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
                    pending = Some(TaskBatchReservationAttempt::decode_from_slice(&record.payload)?)
                }
                Some(RESERVATIONS_CANCELLED) => pending = None,
                _ => {}
            }
            next = record.sequence + 1;
        }
        if let Some(attempt) = pending {
            ensure!(
                attempt.manifest.as_option() == Some(&decision.manifest),
                "accepted batch manifest differs from admission"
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
                "invalid staged task event"
            );
            let event = ThreadEvent::decode_from_slice(&record.payload)?;
            thread_id(&event.thread_id)?;
            ensure!(
                event.actor == decision.actor && event.channel == decision.manifest.channel,
                "staged task scope mismatch"
            );
            if previous.as_ref() != Some(&event.thread_id) {
                ensure!(threads.insert(event.thread_id.clone()), "noncontiguous staged task");
                previous = Some(event.thread_id.clone());
            }
            next = record.sequence + 1;
            events.push(event);
        }
        ensure!(
            !threads.is_empty()
                && threads.len() == decision.manifest.thread_ids.len()
                && decision.manifest.thread_ids.iter().all(|id| threads.remove(id)),
            "task batch manifest and staged events disagree"
        );
        Ok(events)
    }

    async fn create_batch_thread(&self, board: &str, actor: &str, group: &[ThreadEvent]) -> Result<()> {
        let thread = &group.first().context("empty staged task")?.thread_id;
        let subject = format!("trogonai.board.v1.events.{board}.thread.{thread}");
        let events = group
            .iter()
            .map(|event| Ok(SubjectEvent::encoded(event.event_type()?, EventEncode::encode(event)?)))
            .collect::<Result<Vec<_>>>()?;
        if self.append_after_subject_sequence(&subject, 0, actor, events).await? {
            return Ok(());
        }
        // Another helper may have populated this thread and a caller may already have edited it.
        // Only the original, immutable prefix proves that this batch created it.
        let mut next = 1;
        for event in group {
            let record = self.stream().get_first_raw_message_by_subject(&subject, next).await?;
            let kind = event.event_type()?;
            ensure!(
                record
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .is_some_and(|v| v.as_str() == kind)
                    && record.payload.as_ref() == EventEncode::encode(event)?,
                "task batch thread identity collision"
            );
            next = record.sequence + 1;
        }
        Ok(())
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
            if record
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_some_and(|v| v.as_str() == ACCEPTED)
            {
                self.store.finish_batch(board, record.subject.as_str()).await?;
            }
            if let Some(kind) = record.headers.get(TROGON_EVENT_TYPE)
                && matches!(kind.as_str(), RESERVATIONS_STARTED | RESERVATIONS_CANCELLED)
            {
                let attempt = TaskBatchReservationAttempt::decode_from_slice(&record.payload)?;
                if kind.as_str() == RESERVATIONS_CANCELLED {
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
                            .cancel_batch_attempt(
                                board,
                                record.subject.as_str(),
                                &attempt,
                                Cancellation::ExpiredAt(now),
                            )
                            .await?;
                    } else {
                        earliest_pending.get_or_insert(record.sequence);
                    }
                }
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
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
