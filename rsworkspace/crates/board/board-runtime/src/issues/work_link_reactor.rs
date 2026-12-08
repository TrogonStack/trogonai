use super::{IssueError, IssueEvent, LedgerEvent, Store, WorkState, proto};
use crate::lookup_index::{Checkpoint, ProjectionError};
use anyhow::{Context, Result};
use trogon_decider_nats::{CheckpointSequence, ProjectionApply, Projector};
use trogon_decider_runtime::StreamEvent;

struct WorkLinks<'a> {
    store: &'a Store,
    board: &'a str,
}

fn decode_mutation(record: &StreamEvent) -> Result<Option<IssueEvent>> {
    let event = record
        .decode::<LedgerEvent>()?
        .into_decoded()
        .context("unrecognized issue ledger event")?;
    Ok(proto::decode_issue(&event)?)
}

fn invalid_link(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<IssueError>(),
        Some(IssueError::Missing | IssueError::Invalid(_))
    ) || error.is::<crate::InvalidRequestError>()
}

impl ProjectionApply for WorkLinks<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = record.stream_position;
        let mutation = match decode_mutation(&record) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(board = self.board, sequence = sequence.as_u64(), event_type = %record.event.r#type,
                    reason = %error, "skipping undecodable issue ledger record");
                return Ok(sequence.into());
            }
        };
        if let Some(issue) = mutation
            && let Some(link) = issue.work
            && link.state == WorkState::Active
        {
            let board = self.board;
            let task = link.task_id.as_str();
            let id = link.issue_id.as_str();
            if id != issue.issue.id {
                tracing::warn!(
                    board,
                    issue = id,
                    task,
                    sequence = sequence.as_u64(),
                    reason = "link belongs to another issue",
                    "skipping work link"
                );
            } else if let Err(error) =
                Box::pin(self.store.reconcile_work_link(board, id, task, &issue.actor, None)).await
            {
                if !invalid_link(&error) {
                    return Err(error.into());
                }
                tracing::warn!(board, issue = id, task, sequence = sequence.as_u64(), reason = %error, "skipping work link");
            }
        }
        Ok(sequence.into())
    }
}

impl Store {
    pub(crate) async fn reconcile_recorded_work_links(&self, board: &str) -> Result<()> {
        let checkpoint = Checkpoint {
            bucket: &self.snapshots,
            key: format!("board.work-links.v1.{board}"),
            replay_all: false,
        };
        Box::pin(
            Projector::new(self.stream().clone(), "board-work-links", checkpoint)
                .with_filter_subject(format!("trogonai.board.v1.events.{board}.issue.issues"))
                .catch_up(WorkLinks { store: self, board }),
        )
        .await?;
        Ok(())
    }
}
