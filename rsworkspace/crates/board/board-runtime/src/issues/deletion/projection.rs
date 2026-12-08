use anyhow::{Context, Result};
use async_nats::jetstream::{
    self, kv,
    stream::{LastRawMessageErrorKind, RawMessageErrorKind},
};
use buffa::Message;
use trogon_decider_nats::{
    CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector, StreamStoreError, StreamSubject,
    TROGON_EVENT_TYPE, append_stream, subject_current_position,
};
use trogon_decider_runtime::{Event, Headers, StreamEvent};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_proto::issues::v1;

use super::{DeletedIssue, DeletedThread};
use crate::issues::{last_proto, proto};
use crate::lookup_index::{Checkpoint, ProjectionError};
use crate::{Store, board_id};

pub(crate) struct DeletionProjection {
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
    checkpoints: kv::Store,
}

impl DeletionProjection {
    pub(crate) fn new(js: jetstream::Context, stream: jetstream::stream::Stream, checkpoints: kv::Store) -> Self {
        Self {
            js,
            stream,
            checkpoints,
        }
    }

    pub(crate) async fn deleted(&self, board: &str, id: &str) -> Result<bool> {
        // A checkpoint can only advance after its marker and both fences exist.
        // Read it before the marker so a concurrent projector cannot hide a decision.
        let mut cursor = self.checkpoint(board).load().await?.as_u64();
        if last_proto::<v1::DeletedIssue>(
            &self.stream,
            format!("trogonai.board.v1.events.{board}.issue_deleted.{id}"),
        )
        .await?
        .is_some()
        {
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

    pub(super) async fn project(&self, board: &str, record: &DeletedIssue) -> Result<()> {
        crate::thread_id(&record.id)?;
        let prefix = format!("trogonai.board.v1.events.{board}");
        let thread = DeletedThread {
            board: board.into(),
            channel: record.channel.clone(),
        };
        let artifact = v1::IssueLocation {
            board: board.into(),
            id: record.id.clone(),
            number: record.number,
        };
        for (subject, kind, content) in [
            (
                format!("{prefix}.thread.{}", record.id),
                "issue.deletion_fence",
                thread.encode_proto(),
            ),
            (
                format!("{prefix}.artifacts.artifacts-{}", record.id),
                "issue.deletion_fence",
                artifact.encode_to_vec(),
            ),
            (
                format!("{prefix}.issue_deleted.{}", record.id),
                "issue.deleted",
                record.encode_proto(),
            ),
        ] {
            let event = Event {
                id: UuidV7Generator.now_v7().into(),
                r#type: kind.into(),
                headers: Headers::from_entries([("actor", record.actor.as_str())])?,
                content,
            };
            self.append_once(StreamSubject::new(subject)?, &event).await?;
        }
        Ok(())
    }

    async fn append_once(&self, subject: StreamSubject, event: &Event) -> Result<()> {
        loop {
            let expected = match self.stream.get_last_raw_message_by_subject(subject.as_str()).await {
                Ok(msg)
                    if msg
                        .headers
                        .get(TROGON_EVENT_TYPE)
                        .is_some_and(|h| h.as_str() == event.r#type)
                        && msg.payload.as_ref() == event.content =>
                {
                    return Ok(());
                }
                Ok(msg) => msg.sequence,
                Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => 0,
                Err(error) => return Err(error.into()),
            };
            match append_stream(&self.js, subject.clone(), Some(expected), std::slice::from_ref(event)).await {
                Ok(_) => return Ok(()),
                Err(StreamStoreError::WrongExpectedVersion) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn decode_tombstone(payload: &[u8]) -> Result<DeletedIssue> {
    if payload.first() == Some(&b'{') {
        return Ok(proto::deleted_issue_from_proto(
            &trogonai_proto::issues::decode_legacy_tombstone(payload)?,
        )?);
    }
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
            let tombstone = decode_tombstone(&record.event.content)?;
            self.projection.project(self.board, &tombstone).await?;
        }
        Ok(record.stream_position.into())
    }
}

impl Store {
    pub(crate) async fn reconcile_issue_deletions(&self, board: &str) -> Result<()> {
        Box::pin(self.deletions.catch_up(board)).await
    }
}
