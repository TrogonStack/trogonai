use anyhow::{Context, Result, ensure};
use async_nats::jetstream::kv;
use board_domain::{
    board::ChannelPath,
    thread::{Message, ThreadError},
};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use trogon_decider_nats::ensure_bucket;

use crate::{
    Store,
    access::{AccessError, Caller},
};

pub struct SlackThreadLink {
    pub root: String,
    pub channel: ChannelPath,
    pub target: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackCopy {
    pub thread: String,
    pub message: String,
}

pub fn exportable_slack_reply(message: &Message) -> bool {
    message.no_sync == Some(false)
        && !message.slack_origin.is_set()
        && message
            .content
            .as_option()
            .is_some_and(|content| content.blocks.is_empty() && content.attachments.is_empty())
}

impl Store {
    pub async fn slack_copy_records(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
    ) -> Result<BTreeMap<String, SlackCopy>> {
        let state = self.read_thread(board, caller, thread).await?;
        let Some(metadata) = state
            .root()
            .filter(|root| !root.is_deleted())
            .and_then(|root| root.slack_origin.as_option())
        else {
            return Ok(BTreeMap::new());
        };
        let bucket = if let Some(bucket) = self.slack_copies.get() {
            bucket.clone()
        } else {
            let mut names = self.js.stream_names();
            let mut exists = false;
            while let Some(name) = names.try_next().await? {
                if name == "KV_board-slack-copies" {
                    exists = true;
                    break;
                }
            }
            if !exists {
                return Ok(BTreeMap::new());
            }
            self.js.get_key_value("board-slack-copies").await?
        };
        let mut copies = BTreeMap::new();
        for message in state.messages().filter(|message| !message.is_deleted()) {
            if let Some(value) = bucket.get(format!("{board}.{}", message.id)).await? {
                let copy: SlackCopy = serde_json::from_slice(&value)?;
                ensure!(
                    metadata
                        .origin
                        .as_option()
                        .is_some_and(|origin| copy.thread == origin.thread),
                    "stored Slack copy has another thread"
                );
                copies.insert(message.id.clone(), copy);
            }
        }
        Ok(copies)
    }

    // Imports and delivery share the exact channel opt-in and its original workload.
    async fn read_slack_link(&self, board: &str, caller: &Caller, id: &str) -> Result<(SlackThreadLink, bool)> {
        let thread = self.resolve_thread_id(board, &caller.access, id).await?;
        let state = self.read_thread(board, caller, &thread).await?;
        let root = state
            .root()
            .filter(|root| !root.is_deleted())
            .ok_or(ThreadError::NoThread)?;
        let imported = root.slack_origin.as_option().ok_or(ThreadError::NoThread)?;
        let channel = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        ensure!(
            caller.authored_message(&root.author)
                && caller.can_sync(&self.board_state(board).await?, &channel, &imported.key),
            AccessError::Denied
        );
        let message = state.message(id).ok_or(ThreadError::NoMessage)?;
        let exportable = root.no_sync == Some(false) && message.id != root.id && exportable_slack_reply(message);
        Ok((
            SlackThreadLink {
                root: root.id.clone(),
                channel,
                target: imported
                    .origin
                    .as_option()
                    .context(ThreadError::NoThread)?
                    .thread
                    .clone(),
            },
            exportable,
        ))
    }

    pub async fn slack_thread_link(&self, board: &str, caller: &Caller, id: &str) -> Result<SlackThreadLink> {
        Ok(self.read_slack_link(board, caller, id).await?.0)
    }

    async fn slack_copy_bucket(&self) -> Result<&kv::Store> {
        self.slack_copies
            .get_or_try_init(|| async {
                ensure_bucket(
                    &self.js,
                    kv::Config {
                        bucket: "board-slack-copies".into(),
                        history: 1,
                        ..Default::default()
                    },
                )
                .await
                .map_err(Into::into)
            })
            .await
    }

    pub async fn slack_copy(&self, board: &str, caller: &Caller, id: &str) -> Result<Option<SlackCopy>> {
        let (_, exportable) = self.read_slack_link(board, caller, id).await?;
        if !exportable {
            return Ok(None);
        }
        let bucket = self.slack_copy_bucket().await?;
        let value = bucket.get(format!("{board}.{id}")).await?;
        value
            .map(|value| serde_json::from_slice(&value).map_err(Into::into))
            .transpose()
    }

    pub async fn record_slack_copy(
        &self,
        board: &str,
        caller: &Caller,
        id: &str,
        target: &str,
        copy: SlackCopy,
    ) -> Result<()> {
        let (link, exportable) = self.read_slack_link(board, caller, id).await?;
        ensure!(exportable, AccessError::Denied);
        ensure!(
            target == link.target && copy.thread == link.target,
            crate::InvalidRequest("receipt does not match the linked Slack thread")
        );
        let bucket = self.slack_copy_bucket().await?;
        let key = format!("{board}.{id}");
        match bucket.create(&key, serde_json::to_vec(&copy)?.into()).await {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                let stored = bucket.get(&key).await?.context("Slack copy receipt disappeared")?;
                ensure!(
                    serde_json::from_slice::<SlackCopy>(&stored)? == copy,
                    ThreadError::KeyConflict
                );
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}
