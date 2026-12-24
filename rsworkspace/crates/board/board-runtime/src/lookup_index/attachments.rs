use anyhow::Result;
use async_nats::jetstream::kv;
use board_domain::thread::ThreadEvent;
use trogon_decider_nats::{CheckpointSequence, ProjectionApply, Projector};
use trogon_decider_runtime::StreamEvent;

use super::{Checkpoint, ProjectionError, bucket, observe, posted, rows};
use crate::{Store, board_id, thread_id};

struct Apply<'a> {
    bucket: &'a kv::Store,
    board: &'a str,
}

impl ProjectionApply for Apply<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        if let Some(event) = record
            .decode::<ThreadEvent>()
            .map_err(anyhow::Error::from)?
            .into_decoded()
            && posted(&event)
            && let Some(content) = event.message().and_then(|message| message.content.as_option())
        {
            for attachment in &content.attachments {
                thread_id(&event.thread_id)?;
                observe(
                    self.bucket,
                    format!("{}.{}.{}", self.board, attachment.id, event.thread_id),
                    record.stream_position.as_u64(),
                )
                .await?;
            }
        }
        Ok(record.stream_position.into())
    }
}

pub(crate) async fn thread_candidates(store: &Store, board: &str, attachment: &str) -> Result<Vec<String>> {
    board_id(board)?;
    let refs = store
        .attachment_refs
        .get_or_try_init(|| bucket(&store.js, "board-attachment-refs"))
        .await?;
    let checkpoint = Checkpoint {
        bucket: &store.snapshots,
        key: format!("board.attachment-refs.v1.{board}"),
        replay_all: false,
    };
    Projector::new(store.stream().clone(), "board-attachment-refs", checkpoint)
        .with_filter_subject(format!("trogonai.board.v1.events.{board}.thread.*"))
        .catch_up(Apply { bucket: refs, board })
        .await?;
    Ok(rows(refs, &format!("{board}.{attachment}"), usize::MAX)
        .await?
        .into_iter()
        .map(|(thread, _)| thread)
        .collect())
}
