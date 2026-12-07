use std::collections::{BTreeSet, VecDeque};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant},
    thread::{ActorProfile, Content, SlackImportOrigin, ThreadError, ThreadState},
    watcher::Owner,
};
use serde::{Deserialize, Serialize};
use trogon_decider_nats::ensure_bucket;

use crate::{
    InvalidRequest, Store,
    access::{AccessError, Caller, SlackRootImport},
    board_id,
};

mod constants;
use constants::{CAS_ATTEMPTS, MAX_PENDING, MAX_PENDING_PER_THREAD, MAX_QUEUE_BYTES, MAX_THREAD_QUEUE_BYTES};

#[derive(Clone, Deserialize, Serialize)]
pub struct SlackReply {
    pub thread: String,
    pub key: String,
    pub origin: SlackImportOrigin,
    pub author: String,
    pub display: ActorProfile,
    pub content: Content,
}

impl SlackReply {
    fn already_imported(&self, state: &ThreadState) -> bool {
        state.messages().any(|message| {
            message
                .slack_origin
                .as_option()
                .is_some_and(|metadata| {
                    metadata.key == self.key && metadata.origin.as_option() == Some(&self.origin)
                })
        })
    }

    fn same_origin(&self, other: &Self) -> bool {
        self.thread == other.thread && self.key == other.key && self.origin == other.origin
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SlackInboundError {
    #[error("the Board Slack reply queue is full")]
    Full,
    #[error("the Board Slack reply queue changed concurrently")]
    Contended,
}

#[derive(Clone, Deserialize, Serialize)]
struct Pending {
    id: String,
    owner: Owner,
    channel: ChannelPath,
    reply: SlackReply,
}

impl Store {
    async fn slack_inbound_bucket(&self) -> Result<&kv::Store> {
        self.slack_inbound
            .get_or_try_init(|| async {
                Ok(ensure_bucket(
                    &self.js,
                    kv::Config {
                        bucket: "board-slack-inbound".into(),
                        history: 1,
                        max_value_size: MAX_QUEUE_BYTES as i32,
                        ..Default::default()
                    },
                )
                .await?)
            })
            .await
    }

    pub async fn enqueue_slack_reply(&self, board: &str, caller: &Caller, reply: SlackReply) -> Result<()> {
        board_id(board)?;
        ensure!(
            ConnectorSyncGrant::valid_key(&reply.key)
                && reply
                    .author
                    .strip_prefix(&format!("{}:user:", reply.key))
                    .is_some_and(|author| !author.is_empty())
                && !reply.content.markdown.trim().is_empty()
                && reply.content.blocks.is_empty()
                && reply.content.attachments.is_empty(),
            InvalidRequest("invalid Slack reply import")
        );
        let (channel, state) = self
            .slack_reply_target(board, caller, &reply.thread, &reply.key, &reply.origin.thread)
            .await?;
        let linked = &state
            .root()
            .and_then(|root| root.slack_origin.as_option())
            .context(ThreadError::NoMessage)?
            .origin
            .as_option()
            .context(ThreadError::NoMessage)?;
        ensure!(
            reply.origin.channel == linked.channel
                && reply.origin.message != linked.message
                && !reply.origin.message.is_empty(),
            InvalidRequest("Slack reply origin does not match its root")
        );
        if reply.already_imported(&state) {
            return Ok(());
        }
        let item = Pending {
            id: ulid::Ulid::new().to_string(),
            owner: caller.owner(),
            channel,
            reply,
        };
        let bucket = self.slack_inbound_bucket().await?;
        for _ in 0..CAS_ATTEMPTS {
            let (revision, mut pending) = read_queue(bucket, board).await?;
            if pending.iter().any(|entry| entry.reply.same_origin(&item.reply)) {
                return Ok(());
            }
            let thread_pending: Vec<_> = pending
                .iter()
                .filter(|entry| entry.reply.thread == item.reply.thread)
                .chain([&item])
                .collect();
            ensure!(
                pending.len() < MAX_PENDING
                    && thread_pending.len() <= MAX_PENDING_PER_THREAD
                    && serde_json::to_vec(&thread_pending)?.len() <= MAX_THREAD_QUEUE_BYTES,
                SlackInboundError::Full
            );
            pending.push_back(item.clone());
            if write_queue(bucket, board, revision, &pending).await? {
                return Ok(());
            }
        }
        Err(SlackInboundError::Contended.into())
    }

    pub async fn tick_slack_replies<A>(&self, board: &str, authenticate: A) -> Result<()>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        board_id(board)?;
        let bucket = self.slack_inbound_bucket().await?;
        let (_, pending) = read_queue(bucket, board).await?;
        let mut threads = BTreeSet::new();
        let mut error = None;
        // Only the first item from each thread can run in this pass.
        for item in &pending {
            if !threads.insert(item.reply.thread.as_str()) {
                continue;
            }
            let result = async {
                let caller = authenticate(&item.owner).await?;
                if self.apply_queued_slack_reply(board, caller.as_ref(), item).await? {
                    settle(bucket, board, &item.id).await?;
                }
                anyhow::Ok(())
            }
            .await;
            if let Err(cause) = result {
                error = Some(cause);
            }
        }
        error.map_or(Ok(()), Err)
    }

    async fn apply_queued_slack_reply(&self, board: &str, caller: Option<&Caller>, item: &Pending) -> Result<bool> {
        let Some(caller) = caller.filter(|caller| caller.owner() == item.owner) else {
            return Ok(true);
        };
        let reply = &item.reply;
        let state = match self
            .slack_reply_state(
                board,
                caller,
                &reply.thread,
                &item.channel,
                &reply.key,
                &reply.origin.thread,
            )
            .await
        {
            Ok(state) => state,
            Err(error) => return settle_after_failure(error),
        };
        if reply.already_imported(&state) {
            return Ok(true);
        }
        let receipt_id = format!("inbound:{}", item.id);
        let result = Box::pin(self.import_slack_reply(
            board,
            caller,
            &reply.thread,
            SlackRootImport {
                channel: &item.channel,
                key: &reply.key,
                id: &receipt_id,
                external_thread: &reply.origin.thread,
                actor_profile: &reply.author,
                display: reply.display.clone(),
                content: reply.content.clone(),
                origin: Some(reply.origin.clone()),
                no_sync: true,
            },
        ))
        .await;
        match result {
            Ok(_) => Ok(true),
            Err(error) => settle_after_failure(error),
        }
    }
}

fn settle_after_failure(error: anyhow::Error) -> Result<bool> {
    if error.is::<AccessError>()
        || error.is::<InvalidRequest>()
        || matches!(
            error.downcast_ref::<ThreadError>(),
            Some(ThreadError::NoMessage | ThreadError::NoThread | ThreadError::Deleted | ThreadError::Invalid(_))
        )
    {
        return Ok(true);
    }
    if matches!(
        error.downcast_ref::<ThreadError>(),
        Some(ThreadError::Locked | ThreadError::MessageExists)
    ) {
        return Ok(false);
    }
    Err(error)
}

async fn read_queue(bucket: &kv::Store, board: &str) -> Result<(u64, VecDeque<Pending>)> {
    match bucket.entry(board).await? {
        Some(entry) => Ok((entry.revision, serde_json::from_slice(&entry.value)?)),
        None => Ok((0, VecDeque::new())),
    }
}

async fn write_queue(bucket: &kv::Store, board: &str, revision: u64, pending: &VecDeque<Pending>) -> Result<bool> {
    let body = serde_json::to_vec(pending)?;
    ensure!(body.len() <= MAX_QUEUE_BYTES, SlackInboundError::Full);
    match bucket.update(board, body.into(), revision).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn settle(bucket: &kv::Store, board: &str, id: &str) -> Result<()> {
    for _ in 0..CAS_ATTEMPTS {
        let (revision, mut pending) = read_queue(bucket, board).await?;
        let Some(index) = pending.iter().position(|item| item.id == id) else {
            return Ok(());
        };
        pending.remove(index);
        if write_queue(bucket, board, revision, &pending).await? {
            return Ok(());
        }
    }
    Err(SlackInboundError::Contended.into())
}
