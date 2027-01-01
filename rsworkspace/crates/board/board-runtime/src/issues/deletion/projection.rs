use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv, stream::RawMessageErrorKind};
use buffa::Message;
use trogon_decider_nats::{
    CheckpointSequence, JetStreamStore, ProjectionApply, ProjectionCheckpointStore, Projector, StreamSubject,
    TROGON_EVENT_TYPE, subject_current_position,
};
use trogon_decider_runtime::{
    CommandError, CommandExecution, ConflictRetryLimit, DecisionError, Headers, ReplayError, StreamEvent,
};
use trogonai_board_issues_proto::v1;

use super::constants::STEP_RETRIES;
use super::fence::{FenceDeletedIssue, IssueDeletionFenceTerminalReason};
use super::process::{DeletionProcessError, DeletionStep, IssueDeletionTerminalReason, RecordDeletionStep};
use super::subjects::DeletionSubjects;
use super::{DeletedIssue, DeletedThread};
use crate::issues::proto;
use crate::lookup_index::{Checkpoint, ProjectionError};
use crate::{Store, board_id};

/// A deletion record, or the history its process replays, that no retry can read.
///
/// Catch-up skips such a record so it cannot stall every later deletion on the board.
#[derive(Debug, thiserror::Error)]
#[error("unreadable issue deletion history")]
struct UnreadableDeletionError;

/// Drives the deletion process manager and tracks how far the issue ledger has been reacted to.
///
/// The checkpoint is only a consumer cursor over the ledger: every fact the
/// process depends on lives in the ledger or in the process manager stream.
pub(crate) struct DeletionProjection {
    stream: jetstream::stream::Stream,
    checkpoints: kv::Store,
    store: JetStreamStore<DeletionSubjects>,
}

impl DeletionProjection {
    pub(crate) fn new(
        js: jetstream::Context,
        stream: jetstream::stream::Stream,
        checkpoints: kv::Store,
    ) -> Result<Self> {
        let store = JetStreamStore::builder(js, stream.clone(), checkpoints.clone())
            .with_subject_resolver(DeletionSubjects::new()?);
        Ok(Self {
            stream,
            checkpoints,
            store,
        })
    }

    pub(crate) async fn deleted(&self, board: &str, id: &str) -> Result<bool> {
        // A checkpoint can only advance after the process manager completed.
        // Read it before the process stream so a concurrent projector cannot hide a decision.
        let mut cursor = self.checkpoint(board).load().await?.as_u64();
        let process = StreamSubject::new(format!("trogonai.board.v1.events.{board}.issue_deleted.{id}"))?;
        if subject_current_position(&self.stream, &process).await?.is_some() {
            return Ok(true);
        }
        let ledger = StreamSubject::new(format!("trogonai.board.v1.events.{board}.issue.issues"))?;
        let head = subject_current_position(&self.stream, &ledger)
            .await?
            .map_or(0, |p| p.as_u64());
        if cursor > head {
            cursor = 0;
        }
        while cursor < head {
            let message = match self
                .stream
                .get_first_raw_message_by_subject(ledger.as_str(), cursor + 1)
                .await
            {
                Ok(message) if message.sequence <= head => message,
                Ok(_) => break,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(error) => return Err(error.into()),
            };
            cursor = message.sequence;
            if message
                .headers
                .get(TROGON_EVENT_TYPE)
                .is_some_and(|kind| kind.as_str() == "issue.deleted")
                && decode_tombstone(&message.payload)?.id == id
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn checkpoint(&self, board: &str) -> Checkpoint<'_> {
        Checkpoint {
            bucket: &self.checkpoints,
            key: format!("board.issue-deletions.v1.{board}"),
            replay_all: false,
        }
    }

    async fn catch_up(&self, board: &str) -> Result<()> {
        board_id(board)?;
        let checkpoint = self.checkpoint(board);
        Projector::new(self.stream.clone(), "board-issue-deletions", checkpoint)
            .with_filter_subject(format!("trogonai.board.v1.events.{board}.issue.issues"))
            .catch_up(Apply {
                projection: self,
                board,
            })
            .await?;
        Ok(())
    }

    /// Runs the deletion process manager for `record` until it completes.
    ///
    /// Every step is idempotent, so a caller that crashed at any point resumes
    /// by running the process again: recorded steps are skipped and a fence
    /// that already exists is not written twice.
    pub(super) async fn project(&self, board: &str, record: &DeletedIssue) -> Result<()> {
        crate::issues::issue_id(&record.id)?;
        let process = format!("{board}.issue_deleted.{}", record.id);
        let state = proto::deleted_issue_to_proto(record);
        self.record(&process, DeletionStep::Started, &state, &record.actor)
            .await?;
        let thread = DeletedThread {
            board: board.into(),
            channel: record.channel.clone(),
        };
        self.fence(
            format!("{board}.thread.{}", crate::issues::discussion_id(&record.id)?),
            thread.encode_proto(),
            &record.actor,
        )
        .await?;
        self.record(&process, DeletionStep::ThreadFenced, &state, &record.actor)
            .await?;
        let artifacts = v1::IssueLocation {
            board: board.into(),
            id: record.id.clone(),
            number: record.number,
        };
        self.fence(
            format!("{board}.artifacts.artifacts-{}", record.id),
            artifacts.encode_to_vec(),
            &record.actor,
        )
        .await?;
        self.record(&process, DeletionStep::ArtifactsFenced, &state, &record.actor)
            .await?;
        self.record(&process, DeletionStep::Completed, &state, &record.actor)
            .await
    }

    async fn record(&self, process: &str, step: DeletionStep, record: &v1::DeletedIssue, actor: &str) -> Result<()> {
        let command = RecordDeletionStep {
            stream_id: process.to_owned(),
            step,
            record: record.clone(),
        };
        let result = Box::pin(
            CommandExecution::new(&self.store, &command)
                .with_headers(Headers::from_entries([("actor", actor)])?)
                .with_conflict_retry(ConflictRetryLimit::try_new(STEP_RETRIES)?)
                .execute(),
        )
        .await;
        match result {
            Ok(_) => Ok(()),
            // A resumed or concurrent run already recorded this step.
            Err(CommandError::Decision(
                DecisionError::Rejected(DeletionProcessError::AlreadyRecorded)
                | DecisionError::Terminal {
                    reason: IssueDeletionTerminalReason::Completed,
                    ..
                },
            )) => Ok(()),
            Err(error @ CommandError::Replay(ReplayError::Decode(_))) => {
                Err(anyhow::Error::from(error).context(UnreadableDeletionError))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn fence(&self, stream_id: String, payload: Vec<u8>, actor: &str) -> Result<()> {
        let command = FenceDeletedIssue { stream_id, payload };
        let result = Box::pin(
            CommandExecution::new(&self.store, &command)
                .with_headers(Headers::from_entries([("actor", actor)])?)
                .with_conflict_retry(ConflictRetryLimit::try_new(STEP_RETRIES)?)
                .execute(),
        )
        .await;
        match result {
            Ok(_) => Ok(()),
            // A resumed process finds the fence it wrote before the crash.
            Err(CommandError::Decision(DecisionError::Terminal {
                reason: IssueDeletionFenceTerminalReason::Fenced,
                ..
            })) => Ok(()),
            Err(error @ CommandError::Replay(ReplayError::Decode(_))) => {
                Err(anyhow::Error::from(error).context(UnreadableDeletionError))
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn decode_tombstone(payload: &[u8]) -> Result<DeletedIssue> {
    let event = v1::IssueDeleted::decode_from_slice(payload)?;
    Ok(proto::deleted_issue_from_proto(
        event.deleted.as_option().context("missing deletion record")?,
    )?)
}

struct Apply<'a> {
    projection: &'a DeletionProjection,
    board: &'a str,
}

impl ProjectionApply for Apply<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        if record.event.r#type == "issue.deleted" {
            let tombstone = decode_tombstone(&record.event.content)
                .and_then(|tombstone| crate::issues::issue_id(&tombstone.id).map(|()| tombstone))
                .context(UnreadableDeletionError);
            let projected = match tombstone {
                Ok(tombstone) => self.projection.project(self.board, &tombstone).await,
                Err(error) => Err(error),
            };
            match projected {
                Ok(()) => {}
                Err(error) if error.is::<UnreadableDeletionError>() => tracing::warn!(
                    board = self.board,
                    sequence = record.stream_position.as_u64(),
                    reason = format!("{error:#}"),
                    "skipping issue deletion that cannot be read"
                ),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(record.stream_position.into())
    }
}

impl Store {
    #[cfg(feature = "test-support")]
    pub fn fail_issue_deletion_catch_up(&mut self) {
        self.fail_deletion_catch_up = true;
    }

    pub(crate) async fn reconcile_issue_deletions(&self, board: &str) -> Result<()> {
        #[cfg(feature = "test-support")]
        anyhow::ensure!(
            !self.fail_deletion_catch_up,
            "simulated issue deletion catch-up failure"
        );
        Box::pin(self.deletions.catch_up(board)).await
    }
}
