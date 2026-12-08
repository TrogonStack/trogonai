use std::collections::BTreeMap;

use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::thread::{ThreadChange, ThreadError, ThreadEvent, ThreadState};
use trogon_decider::{Decider, Decision, EventEncode, EventType, WritePrecondition};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};
use trogonai_proto::board::threads::v1::{TaskBatchManifest, TaskQuarantined};

use crate::{Family, Store};

struct Quarantine<'a> {
    thread: &'a str,
    conflict: TaskQuarantined,
}

impl Decider for Quarantine<'_> {
    type StreamId = str;
    type State = ThreadState;
    type Event = ThreadEvent;
    type DecideError = ThreadError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.thread
    }

    fn decide(state: &ThreadState, command: &Self) -> Result<Decision<Self>, ThreadError> {
        if state.task_quarantine.is_set() {
            return Err(ThreadError::NoChange);
        }
        if state.task().is_none() {
            return Err(ThreadError::NoTask);
        }
        Ok(Decision::event(ThreadEvent {
            change: ThreadChange {
                change: Some(command.conflict.clone().into()),
            }
            .into(),
            ..Default::default()
        }))
    }
}

impl Store {
    pub(super) async fn quarantine_batch_dependents(
        &self,
        board: &str,
        batch: &str,
        manifest: &mut TaskBatchManifest,
        staged: &[ThreadEvent],
    ) -> Result<()> {
        if manifest.quarantined_item_indexes.is_empty() {
            return Ok(());
        }
        let mut conflicts = BTreeMap::new();
        for &index in &manifest.quarantined_item_indexes {
            let root = manifest
                .thread_ids
                .get(index as usize)
                .context("invalid quarantined item")?;
            conflicts.insert(root.as_str(), root.as_str());
        }
        loop {
            let before = conflicts.len();
            for event in staged {
                if !conflicts.contains_key(event.thread_id.as_str())
                    && let Some(task) = event.task.as_option()
                    && let Some(prerequisite) = task.needs().iter().find_map(|id| conflicts.get(id.as_str()).copied())
                {
                    conflicts.insert(event.thread_id.as_str(), prerequisite);
                }
            }
            if before == conflicts.len() {
                break;
            }
        }
        for (index, thread) in manifest.thread_ids.iter().enumerate() {
            let index = u32::try_from(index)?;
            let Some(&prerequisite) = conflicts.get(thread.as_str()) else {
                continue;
            };
            if manifest.quarantined_item_indexes.contains(&index) {
                continue;
            }
            manifest.quarantined_item_indexes.push(index);
            let scope = format!("trogonai.board.v1.events.{board}.thread.{thread}");
            let first = match self.stream().get_first_raw_message_by_subject(&scope, 1).await {
                Ok(record) => record,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => continue,
                Err(error) => return Err(error.into()),
            };
            let expected = staged
                .iter()
                .find(|e| e.thread_id == *thread)
                .context("missing staged root")?;
            if self.deletions.deleted(board, thread).await?
                || first
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .is_none_or(|h| Some(h.as_str()) != expected.event_type().ok())
                || first.payload.as_ref() != EventEncode::encode(expected)?
            {
                continue;
            }
            let aggregate = self.aggregate(board, Family::Thread)?;
            let command = Quarantine {
                thread,
                conflict: TaskQuarantined {
                    batch: batch.into(),
                    item_index: index,
                    prerequisite: prerequisite.into(),
                },
            };
            match CommandExecution::new(&aggregate, &command)
                .with_conflict_retry(ConflictRetryLimit::try_new(10)?)
                .execute()
                .await
            {
                Ok(_) | Err(CommandError::Decide(ThreadError::NoChange)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        manifest.quarantined_item_indexes.sort_unstable();
        Ok(())
    }
}
