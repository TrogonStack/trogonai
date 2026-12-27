use super::{Lookups, MessageAnchor};
use crate::{access::Caller, feed::Cursor};
use anyhow::{Context, Result, ensure};
use async_nats::jetstream::consumer::{DeliverPolicy, pull};
use board_domain::thread::{Message, ThreadEvent};
use futures_util::StreamExt;
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_nats::jetstream::ReadConsumer;

pub struct Comment {
    pub thread_id: String,
    pub issue_number: u64,
    pub message: Message,
    pub created_cursor: Cursor,
}

impl Lookups {
    async fn comment_at(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        anchor: MessageAnchor,
    ) -> Result<Option<Comment>> {
        if anchor.thread == id {
            return Ok(None);
        }
        let Some(issues) = self
            .store
            .visible_issue_endpoints(
                board,
                &caller.access,
                &[&crate::issues::issue_for_thread(&anchor.thread)?],
            )
            .await?
        else {
            return Ok(None);
        };
        let state = Box::pin(self.store.read_thread(board, caller, &anchor.thread)).await?;
        Ok(state.message(id).cloned().map(|message| Comment {
            thread_id: anchor.thread,
            issue_number: issues[0].number,
            message,
            created_cursor: anchor.cursor,
        }))
    }
    pub async fn issue_comment(&self, board: &str, caller: &Caller, id: &str) -> Result<Option<Comment>> {
        let Some(anchor) = self.message(board, &caller.access, id).await? else {
            return Ok(None);
        };
        self.comment_at(board, caller, id, anchor).await
    }
    pub async fn issue_comments<F, Fut>(
        &self,
        board: &str,
        after: Option<&Cursor>,
        size: usize,
        mut authenticate: F,
    ) -> Result<(Vec<Comment>, Option<Cursor>)>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Caller>>,
    {
        let start = after.map(|c| c.next_sequence(board)).transpose()?.unwrap_or(1);
        crate::board_id(board)?;
        let consumer = self
            .store
            .stream()
            .create_consumer(pull::OrderedConfig {
                filter_subject: "trogonai.board.v1.events.*.thread.*".into(),
                deliver_policy: DeliverPolicy::ByStartSequence { start_sequence: start },
                ..Default::default()
            })
            .await?;
        let count = consumer.cached_info().num_pending;
        let _finished = ReadConsumer::new(self.store.stream(), &consumer.cached_info().name);
        let mut messages = consumer.messages().await?;
        let mut comments = Vec::new();
        for _ in 0..count {
            let record = messages.next().await.context("comment event consumer ended")??;
            let kind = record
                .headers
                .as_ref()
                .and_then(|h| h.get(TROGON_EVENT_TYPE))
                .context("missing thread event type")?
                .as_str();
            let EventDecodeOutcome::Decoded(event) = ThreadEvent::decode(EventData::new(kind, &record.payload))? else {
                continue;
            };
            if event.kind() != "message.posted" {
                continue;
            }
            let (home, thread) = record
                .subject
                .as_str()
                .strip_prefix("trogonai.board.v1.events.")
                .and_then(|s| s.split_once(".thread."))
                .context("invalid issue comment subject")?;
            ensure!(thread == event.thread_id, "issue comment subject mismatch");
            if self.store.logical_content_board(home, thread).await?.as_deref() != Some(board) {
                continue;
            }
            if event.thread_id == event.message.id {
                continue;
            }
            let seq = record
                .info()
                .map_err(|e| anyhow::anyhow!("invalid comment delivery metadata: {e}"))?
                .stream_sequence;
            let caller = authenticate().await?;
            let anchor = MessageAnchor {
                thread: event.thread_id,
                cursor: Cursor::at(board, seq),
                channel: event.channel.parse()?,
            };
            if let Some(comment) = self.comment_at(board, &caller, &event.message.id, anchor).await?
                && !comment.message.is_deleted()
            {
                if comments.len() == size {
                    let next = comments.last().map(|c: &Comment| c.created_cursor.clone());
                    return Ok((comments, next));
                }
                comments.push(comment);
            }
        }
        Ok((comments, None))
    }
}
