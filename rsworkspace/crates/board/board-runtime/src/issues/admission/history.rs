use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootOwner {
    Issue,
    Batch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Materialization {
    Vacant,
    Owned(RootOwner),
    Fenced,
}

impl Materialization {
    pub(crate) fn winner(self, issue_created: NonZeroU64, batch_accepted: NonZeroU64) -> Option<RootOwner> {
        match self {
            Self::Fenced => None,
            Self::Owned(owner) => Some(owner),
            Self::Vacant if issue_created < batch_accepted => Some(RootOwner::Issue),
            Self::Vacant => Some(RootOwner::Batch),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("historical root conflict for {root} between issue {issue} and batch {batch} item {item_index}")]
pub struct HistoricalRootConflict {
    pub root: String,
    pub issue: String,
    pub batch: String,
    pub item_index: usize,
}

use crate::Store;
use anyhow::{Context, Result};
use async_nats::jetstream::stream::RawMessageErrorKind;
use board_domain::thread::ThreadEvent;
use buffa::Message;
use futures_util::StreamExt;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_proto::board::threads::v1::TaskBatchManifest;
use trogonai_proto::issues::{IssueBookEventCase, LedgerEvent};

impl Store {
    #[cfg(all(test, feature = "test-support"))]
    pub(crate) async fn seed_legacy_issue(
        &self,
        board: &str,
        caller: &crate::access::Caller,
        root: &str,
        data: board_domain::issue::NewIssue,
    ) -> Result<()> {
        let (book, at) = self.issue_book_at(board).await?;
        let command = super::super::Mutation {
            validated_canonical: None,
            root_attempt: None,
            request: super::super::Request::Create(data),
            caller: caller.clone(),
            board: self.board_state(board).await?,
            create_id: root.into(),
            now: 1,
            receipt: None,
        };
        let event = super::super::Mutation::issue_event(&book, &command)?;
        anyhow::ensure!(
            self.commit_at(board, &command, &event.actor, at).await?,
            "legacy fixture raced"
        );
        Ok(())
    }

    pub(crate) async fn historical_root_decision(
        &self,
        board: &str,
        batch: &str,
        index: usize,
        root: &str,
        accepted: u64,
    ) -> Result<Option<(Option<RootOwner>, HistoricalRootConflict)>> {
        let Some((created, issue)) = self.historical_issue_creation(board, root).await? else {
            return Ok(None);
        };
        let fenced =
            self.deletions.deleted(board, root).await? || self.issue_book(board).await?.deleted.contains_key(root);
        let mut materialization = if fenced {
            Materialization::Fenced
        } else {
            Materialization::Vacant
        };
        if !fenced {
            let thread = format!("trogonai.board.v1.events.{board}.thread.{root}");
            let mut next = 1;
            loop {
                let record = match self.stream().get_first_raw_message_by_subject(&thread, next).await {
                    Ok(record) => record,
                    Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                    Err(error) => return Err(error.into()),
                };
                next = record.sequence + 1;
                let kind = record
                    .headers
                    .get(TROGON_EVENT_TYPE)
                    .context("missing thread event type")?
                    .as_str();
                if kind == "issue.deletion_fence" {
                    materialization = Materialization::Fenced;
                    break;
                }
                if crate::fences::is_issue_fence(kind) || materialization != Materialization::Vacant {
                    continue;
                }
                let Some(event) =
                    <ThreadEvent as EventDecode>::decode(EventData::new(kind, &record.payload))?.into_decoded()
                else {
                    continue;
                };
                if event.message().is_none() {
                    continue;
                }
                let issue_key = format!("board.issue.{root}");
                if event.actor == issue.author
                    && event
                        .receipt()
                        .is_some_and(|r| r.key == issue_key && r.message_id == root)
                {
                    materialization = Materialization::Owned(RootOwner::Issue);
                } else {
                    let mut from = 1;
                    materialization = Materialization::Fenced;
                    while from < accepted {
                        let staged = self.stream().get_first_raw_message_by_subject(batch, from).await?;
                        if staged.sequence >= accepted {
                            break;
                        }
                        from = staged.sequence + 1;
                        if staged
                            .headers
                            .get(TROGON_EVENT_TYPE)
                            .is_some_and(|h| h.as_str() == "task.batch_thread_event")
                        {
                            let candidate = ThreadEvent::decode_from_slice(&staged.payload)?;
                            if candidate.thread_id == root {
                                if candidate == event {
                                    materialization = Materialization::Owned(RootOwner::Batch);
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
        let winner = materialization.winner(
            NonZeroU64::new(created).context("missing issue sequence")?,
            NonZeroU64::new(accepted).context("missing batch sequence")?,
        );
        Ok(Some((
            winner,
            HistoricalRootConflict {
                root: root.to_owned(),
                issue: issue.id,
                batch: batch.to_owned(),
                item_index: index,
            },
        )))
    }

    pub(crate) async fn materialize_historical_issue(&self, board: &str, root: &str) -> Result<()> {
        if let Some(issue) = self.issue_book(board).await?.issues.get(root) {
            Box::pin(self.ensure_issue_conversation(board, issue)).await?;
        }
        Ok(())
    }

    pub(crate) async fn historical_batch_acceptance(&self, subject: &str, root: &str) -> Result<Option<(u64, usize)>> {
        let first = self.stream().get_first_raw_message_by_subject(subject, 1).await?;
        if first
            .headers
            .get(TROGON_EVENT_TYPE)
            .is_none_or(|kind| kind.as_str() != "task.batch_thread_event")
        {
            return Ok(None);
        }
        let mut next = first.sequence + 1;
        loop {
            let record = match self.stream().get_first_raw_message_by_subject(subject, next).await {
                Ok(record) => record,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            next = record.sequence + 1;
            if record
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_some_and(|kind| kind.as_str() == "task.batch_accepted")
            {
                let manifest = TaskBatchManifest::decode_from_slice(&record.payload)?;
                return Ok(manifest
                    .thread_ids
                    .iter()
                    .position(|id| id == root)
                    .map(|index| (record.sequence, index)));
            }
        }
    }

    pub(crate) async fn historical_issue_conflict(
        &self,
        board: &str,
        root: &str,
    ) -> Result<Option<HistoricalRootConflict>> {
        if self.historical_issue_creation(board, root).await?.is_none() {
            return Ok(None);
        }
        let filter = format!("trogonai.board.v1.events.{board}.task_batch.*");
        let mut subjects = self.stream().info_with_subjects(filter).await?;
        while let Some(record) = subjects.next().await {
            let (batch, _) = record?;
            let Some((sequence, index)) = self.historical_batch_acceptance(&batch, root).await? else {
                continue;
            };
            if let Some((winner, conflict)) = self
                .historical_root_decision(board, &batch, index, root, sequence)
                .await?
                && winner != Some(RootOwner::Issue)
            {
                return Ok(Some(conflict));
            }
        }
        Ok(None)
    }

    pub(crate) async fn historical_issue_creation(
        &self,
        board: &str,
        root: &str,
    ) -> Result<Option<(u64, board_domain::issue::Issue)>> {
        if root.get(14..17) != Some("brd") {
            return Ok(None);
        }
        let book = self.issue_book(board).await?;
        if book
            .root_attempts
            .values()
            .any(|entry| entry.attempt.root == root && matches!(entry.phase.as_known(), Some(super::Phase::Created)))
        {
            return Ok(None);
        }
        if !book.issues.contains_key(root)
            && !book.deleted.contains_key(root)
            && !book.transfers.moved.contains_key(root)
        {
            return Ok(None);
        }
        let subject = format!("trogonai.board.v1.events.{board}.issue.issues");
        let mut next = 1;
        loop {
            let record = match self.stream().get_first_raw_message_by_subject(&subject, next).await {
                Ok(record) => record,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            next = record.sequence + 1;
            if record
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_none_or(|kind| kind.as_str() != "issue.created")
            {
                continue;
            }
            let event = <LedgerEvent as EventDecode>::decode(EventData::new("issue.created", &record.payload))?
                .into_decoded()
                .context("invalid issue creation")?;
            if matches!(event.event.as_ref(),Some(IssueBookEventCase::Created(created)) if created.root_attempt_id.is_none() && created.event.issue.id == root)
            {
                let issue = crate::issues::proto::decode_issue(&event)?
                    .context("missing issue creation")?
                    .issue;
                return Ok(Some((record.sequence, issue)));
            }
        }
    }
}

#[cfg(test)]
mod tests;
