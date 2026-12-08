use super::{LedgerEvent, Store, WorkState, proto};
use crate::lookup_index::{Checkpoint, ProjectionError};
use anyhow::Result;
use trogon_decider_nats::{CheckpointSequence, ProjectionApply, Projector};
use trogon_decider_runtime::StreamEvent;

struct WorkLinks<'a> {
    store: &'a Store,
    board: &'a str,
}

impl ProjectionApply for WorkLinks<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        if let Some(event) = record
            .decode::<LedgerEvent>()
            .map_err(anyhow::Error::from)?
            .into_decoded()
            && let Some(issue) = proto::decode_issue(&event).map_err(anyhow::Error::from)?
            && let Some(link) = issue.work
            && link.state == WorkState::Active
        {
            Box::pin(
                self.store
                    .reconcile_work_link(self.board, &link.issue_id, &link.task_id, &issue.actor, None),
            )
            .await?;
        }
        Ok(record.stream_position.into())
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
