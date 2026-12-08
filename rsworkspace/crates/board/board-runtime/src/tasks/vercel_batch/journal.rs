use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::{board::ChannelPath, thread::ThreadEvent};
use buffa::Message;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::{CheckpointSequence, ProjectionCheckpointStore, TROGON_EVENT_TYPE};
use trogonai_proto::board::threads::v1::TaskBatchManifest;

use super::VercelBatchReceipt;
use crate::{Store, batch::SubjectEvent, board_id, lookup_index::Checkpoint, tasks::TaskQueue, thread_id};

use super::constants::{ACCEPTED, CREATED, STAGED_THREAD_EVENT};

pub(super) struct BatchDecision {
    pub(super) manifest: TaskBatchManifest,
    actor: String,
    sequence: u64,
    complete: bool,
}

fn decode_manifest(kind: &str, bytes: &[u8]) -> Result<TaskBatchManifest> {
    if kind == CREATED && bytes.first() == Some(&b'{') {
        let receipt: VercelBatchReceipt = serde_json::from_slice(bytes)?;
        return Ok(TaskBatchManifest {
            channel: receipt.channel.as_str().to_owned(),
            request: receipt.request,
            thread_ids: receipt.threads,
        });
    }
    Ok(TaskBatchManifest::decode_from_slice(bytes)?)
}

impl Store {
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
        let Some(decision) = self.batch_decision(subject).await? else {
            return Ok(None);
        };
        let channel: ChannelPath = decision.manifest.channel.parse()?;
        if !decision.complete {
            let events = self.batch_thread_events(subject, &decision).await?;
            if !self.board_state(board).await?.channels().contains(&channel) {
                self.record_channel(board, channel.clone(), &decision.actor).await?;
            }
            for group in events.chunk_by(|a, b| a.thread_id == b.thread_id) {
                self.create_batch_thread(board, &decision.actor, group).await?;
            }
            let complete = SubjectEvent::encoded(CREATED, decision.manifest.encode_to_vec());
            if !self
                .append_after_subject_sequence(subject, decision.sequence, &decision.actor, vec![complete])
                .await?
            {
                ensure!(
                    self.batch_decision(subject).await?.is_some_and(|d| d.complete),
                    "task batch completion conflict"
                );
            }
        }
        Ok(Some(VercelBatchReceipt {
            channel,
            request: decision.manifest.request,
            threads: decision.manifest.thread_ids,
        }))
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
            at = record.sequence;
        }
        checkpoint.save(CheckpointSequence::new(high)).await?;
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
