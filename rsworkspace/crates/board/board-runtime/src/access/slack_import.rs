use anyhow::{Context, Result, ensure};
use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant, Principal},
    thread::{ActorProfile, Content, SlackImportOrigin, ThreadAction, ThreadCommand, ThreadError, ThreadState},
};
use sha2::{Digest, Sha256};

use super::{AccessError, Caller, Store, WriteReceipt};

pub struct SlackRootImport<'a> {
    pub channel: &'a ChannelPath,
    pub key: &'a str,
    pub id: &'a str,
    pub external_thread: &'a str,
    pub actor_profile: &'a str,
    pub display: ActorProfile,
    pub content: Content,
    pub origin: Option<SlackImportOrigin>,
    pub no_sync: bool,
}

pub struct SlackTextEdit<'a> {
    pub key: &'a str,
    pub external_thread: &'a str,
    pub external_message: &'a str,
    pub actor_profile: &'a str,
    pub content: Content,
}

fn root_id(caller: &Caller, external_thread: &str) -> Result<String> {
    let Principal::Workload(workload) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    let digest = Sha256::digest(serde_json::to_vec(&("slack", workload.as_str(), external_thread))?);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(format!(
        "thr-{}",
        ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase()
    ))
}

impl Store {
    pub async fn edit_slack_text(&self, board: &str, caller: &Caller, request: SlackTextEdit<'_>) -> Result<String> {
        let SlackTextEdit {
            key,
            external_thread,
            external_message,
            actor_profile,
            content,
        } = request;
        let author_namespace = format!("{key}:user:");
        ensure!(
            ConnectorSyncGrant::valid_key(key)
                && actor_profile
                    .strip_prefix(&author_namespace)
                    .is_some_and(|id| !id.is_empty())
                && content.blocks.is_empty()
                && content.attachments.is_empty(),
            crate::InvalidRequest("invalid Slack text edit")
        );
        let thread = root_id(caller, external_thread)?;
        let channel = self
            .slack_reply_channel(board, caller, &thread, key, external_thread)
            .await?;
        let profiled = Caller {
            profile: Some(actor_profile.into()),
            ..caller.clone()
        };
        for _ in 0..8 {
            let state = self
                .slack_reply_state(board, caller, &thread, &channel, key, external_thread)
                .await?;
            let root = state.root().context(ThreadError::NoThread)?;
            let metadata = root.slack_origin.as_ref().context(ThreadError::NoMessage)?;
            let message =
                Self::slack_origin_message(&state, caller, metadata, external_message).ok_or(ThreadError::NoMessage)?;
            ensure!(profiled.authored_message(&message.author), AccessError::Denied);
            let current = message.content.as_ref().context(ThreadError::NoMessage)?;
            ensure!(
                current.blocks.is_empty(),
                crate::InvalidRequest("a Slack text edit would remove native blocks")
            );
            if current.markdown == content.markdown {
                return Ok(message.id.clone());
            }
            let mutation = ThreadAction::Edit {
                id: message.id.clone(),
                if_revision: Some(message.revision),
                content: content.clone(),
            };
            self.check_slack_sync(board, caller, &channel, key).await?;
            match Box::pin(self.write_vercel_message(board, &profiled, &thread, None, mutation)).await {
                Ok(receipt) => return Ok(receipt.message_id),
                Err(error) if matches!(error.downcast_ref(), Some(ThreadError::RevisionConflict)) => {}
                Err(error) => return Err(error),
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }

    pub async fn import_slack_root(
        &self,
        board: &str,
        caller: &Caller,
        request: SlackRootImport<'_>,
    ) -> Result<WriteReceipt> {
        let SlackRootImport {
            channel,
            key,
            id,
            external_thread,
            actor_profile,
            display,
            content,
            origin,
            no_sync,
        } = request;
        self.check_slack_sync(board, caller, channel, key).await?;
        let author_namespace = format!("{key}:user:");
        ensure!(
            ConnectorSyncGrant::valid_key(key)
                && !id.is_empty()
                && actor_profile
                    .strip_prefix(author_namespace.as_str())
                    .is_some_and(|id| !id.is_empty())
                && content.blocks.is_empty()
                && content.attachments.is_empty(),
            crate::InvalidRequest("invalid Slack root import")
        );

        let profiled = Caller {
            profile: Some(actor_profile.into()),
            ..caller.clone()
        };
        let actor = profiled.actor();
        let owner = caller.actor();
        let receipt_key = format!("board.slack.import.{key}:{id}");
        let (origin, prior) = match origin {
            Some(origin) => (origin, None),
            None => {
                let (history, message) = self
                    .read_bound_post(board, &profiled, &owner, &receipt_key)
                    .await?
                    .ok_or(ThreadError::NoMessage)?;
                let stored = history
                    .state
                    .root()
                    .filter(|root| root.id == message && root.author == actor)
                    .and_then(|root| root.slack_origin.as_ref())
                    .filter(|metadata| {
                        metadata.key == key
                            && metadata.origin.thread == external_thread
                            && history.state.channel.as_deref() == Some(channel.as_str())
                    })
                    .ok_or(ThreadError::KeyConflict)?;
                (stored.origin.clone(), Some(history.state))
            }
        };
        let namespace = format!("{key}:");
        ensure!(
            origin.thread == external_thread
                && origin.thread.starts_with(&namespace)
                && origin.channel.starts_with(&namespace)
                && !origin.message.is_empty(),
            crate::InvalidRequest("Slack origin does not match connector key")
        );
        let thread = root_id(caller, &origin.thread)?;
        let command = ThreadCommand {
            actor_profile: Some(ActorProfile {
                workflow_repository: None,
                workflow_repository_id: None,
                ..display
            }),
            actor_is_workload: true,
            can_write_locked: false,
            thread_id: thread.clone(),
            actor: actor.clone(),
            idempotency_key: Some(receipt_key.clone()),
            action: ThreadAction::ImportSlackRoot {
                channel: channel.as_str().into(),
                content,
                key: key.into(),
                origin,
                no_sync,
            },
        };
        if let Some(state) = prior {
            ensure!(
                matches!(state.decide(&command), Err(ThreadError::AlreadyApplied { .. })),
                ThreadError::KeyConflict
            );
            self.check_slack_sync(board, caller, channel, key).await?;
            return self.original_receipt(board, &thread, &actor, &receipt_key).await;
        }

        ensure!(
            !self.is_issue_conversation(board, &thread).await?,
            ThreadError::ThreadExists
        );
        let current = self.thread_state(board, &thread).await?;
        ensure!(
            current.thread_id.is_none() || current.receipt_message_id(&actor, &receipt_key).is_some(),
            ThreadError::ThreadExists
        );
        let command = self
            .bind_request_for_owner(board, command, &current, Some(&owner))
            .await?;
        self.check_slack_sync(board, caller, channel, key).await?;
        match Box::pin(self.append_thread(board, &command, None)).await {
            Ok(result) => {
                let event = result.events.as_slice().last().context("Slack import has no event")?;
                Ok(WriteReceipt::from_event(board, event, result.stream_position.as_u64()))
            }
            Err(error) => {
                let state = self.thread_state(board, &thread).await?;
                match state.decide(&command) {
                    Err(ThreadError::AlreadyApplied { .. }) => {
                        self.check_slack_sync(board, caller, channel, key).await?;
                        self.original_receipt(board, &thread, &actor, &receipt_key).await
                    }
                    Err(ThreadError::ThreadExists | ThreadError::Locked) if state.thread_id.is_some() => {
                        Err(ThreadError::ThreadExists.into())
                    }
                    _ => Err(error),
                }
            }
        }
    }

    pub async fn slack_reply_channel(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: &str,
        external_thread: &str,
    ) -> Result<ChannelPath> {
        let (channel, _) = self
            .slack_reply_target(board, caller, thread, key, external_thread)
            .await?;
        Ok(channel)
    }

    pub(crate) async fn slack_reply_target(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        key: &str,
        external_thread: &str,
    ) -> Result<(ChannelPath, ThreadState)> {
        ensure!(
            matches!(caller.access.principal, Principal::Workload(_))
                && caller.profile.is_none()
                && caller.access.delegated_cap.is_none(),
            AccessError::Denied
        );
        ensure!(
            crate::valid_id(thread, "thr-"),
            crate::InvalidRequest("invalid Slack reply target")
        );
        let state = self.thread_state(board, thread).await?;
        let channel: ChannelPath = state.channel.as_deref().context(ThreadError::NoMessage)?.parse()?;
        let state = self
            .slack_reply_state(board, caller, thread, &channel, key, external_thread)
            .await?;
        Ok((channel, state))
    }

    pub async fn import_slack_reply(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        request: SlackRootImport<'_>,
    ) -> Result<WriteReceipt> {
        let SlackRootImport {
            channel,
            key,
            id,
            external_thread,
            actor_profile,
            display,
            content,
            origin,
            no_sync,
        } = request;
        self.check_slack_sync(board, caller, channel, key).await?;
        ensure!(
            crate::valid_id(thread, "thr-"),
            crate::InvalidRequest("invalid Slack reply target")
        );
        let author_namespace = format!("{key}:user:");
        ensure!(
            ConnectorSyncGrant::valid_key(key)
                && !id.is_empty()
                && actor_profile
                    .strip_prefix(author_namespace.as_str())
                    .is_some_and(|id| !id.is_empty())
                && content.blocks.is_empty()
                && content.attachments.is_empty(),
            crate::InvalidRequest("invalid Slack reply import")
        );
        let current = self
            .slack_reply_state(board, caller, thread, channel, key, external_thread)
            .await?;
        let profiled = Caller {
            profile: Some(actor_profile.into()),
            ..caller.clone()
        };
        let actor = profiled.actor();
        let owner = caller.actor();
        let receipt_key = format!("board.slack.import.{key}:{id}");
        let origin = match origin {
            Some(origin) => origin,
            None => {
                let (history, message) = self
                    .read_bound_post(board, &profiled, &owner, &receipt_key)
                    .await?
                    .ok_or(ThreadError::NoMessage)?;
                ensure!(
                    history.state.thread_id.as_deref() == Some(thread),
                    ThreadError::KeyConflict
                );
                history
                    .state
                    .messages
                    .get(&message)
                    .filter(|message| message.id != thread && message.author == actor)
                    .and_then(|message| message.slack_origin.as_ref())
                    .filter(|metadata| metadata.key == key)
                    .ok_or(ThreadError::KeyConflict)?
                    .origin
                    .clone()
            }
        };
        let linked = &current
            .root()
            .context(ThreadError::NoThread)?
            .slack_origin
            .as_ref()
            .context(ThreadError::NoMessage)?
            .origin;
        ensure!(
            origin.thread == external_thread
                && origin.thread == linked.thread
                && origin.channel == linked.channel
                && !origin.message.is_empty(),
            crate::InvalidRequest("Slack reply origin does not match its root")
        );
        let command = ThreadCommand {
            actor_profile: Some(ActorProfile {
                workflow_repository: None,
                workflow_repository_id: None,
                ..display
            }),
            actor_is_workload: true,
            can_write_locked: false,
            thread_id: thread.into(),
            actor: actor.clone(),
            idempotency_key: Some(receipt_key.clone()),
            action: ThreadAction::ImportSlackReply {
                id: String::new(),
                content,
                key: key.into(),
                origin,
                no_sync,
            },
        };
        let command = self
            .bind_request_for_owner(board, command, &current, Some(&owner))
            .await?;
        self.slack_reply_state(board, caller, thread, channel, key, external_thread)
            .await?;
        match Box::pin(crate::lookup::Lookups::reply(self, board, &command)).await {
            Ok(result) => {
                let event = result.events.as_slice().last().context("Slack reply has no event")?;
                Ok(WriteReceipt::from_event(board, event, result.stream_position.as_u64()))
            }
            Err(error) => {
                let state = self
                    .slack_reply_state(board, caller, thread, channel, key, external_thread)
                    .await?;
                match state.decide(&command) {
                    Err(ThreadError::AlreadyApplied { .. }) => {
                        self.original_receipt(board, thread, &actor, &receipt_key).await
                    }
                    _ => Err(error),
                }
            }
        }
    }

    pub(crate) async fn slack_reply_state(
        &self,
        board: &str,
        caller: &Caller,
        thread: &str,
        channel: &ChannelPath,
        key: &str,
        external_thread: &str,
    ) -> Result<ThreadState> {
        self.check_slack_sync(board, caller, channel, key).await?;
        ensure!(
            !self.is_issue_conversation(board, thread).await?,
            ThreadError::NoMessage
        );
        let state = self.thread_state(board, thread).await?;
        let root = state
            .root()
            .filter(|root| !root.is_deleted())
            .ok_or(ThreadError::NoMessage)?;
        let metadata = root
            .slack_origin
            .as_ref()
            .ok_or(crate::InvalidRequest("Slack updates require an imported root"))?;
        ensure!(
            metadata.key == key
                && metadata.origin.thread == external_thread
                && state.channel.as_deref() == Some(channel.as_str()),
            crate::InvalidRequest("Slack source does not match its root")
        );
        ensure!(caller.authored_message(&root.author), AccessError::Denied);
        ensure!(!state.conversation.locked, ThreadError::Locked);
        Ok(state)
    }

    async fn check_slack_sync(&self, board: &str, caller: &Caller, channel: &ChannelPath, key: &str) -> Result<()> {
        ensure!(
            caller.can_sync(&self.board_state(board).await?, channel, key),
            AccessError::Denied
        );
        Ok(())
    }

    pub async fn find_slack_root(
        &self,
        board: &str,
        caller: &Caller,
        external_thread: &str,
        message: Option<&str>,
    ) -> Result<Option<(String, String)>> {
        if !matches!(caller.access.principal, Principal::Workload(_))
            || caller.profile.is_some()
            || caller.access.delegated_cap.is_some()
        {
            return Ok(None);
        }
        let thread = root_id(caller, external_thread)?;
        let state = self.thread_state(board, &thread).await?;
        let Some(root) = state.root().filter(|root| !root.is_deleted()) else {
            return Ok(None);
        };
        let Some(metadata) = &root.slack_origin else {
            return Ok(None);
        };
        let channel: ChannelPath = state.channel.as_deref().context(ThreadError::NoThread)?.parse()?;
        if !caller.authored_message(&root.author)
            || metadata.origin.thread != external_thread
            || !caller.can_sync(&self.board_state(board).await?, &channel, &metadata.key)
        {
            return Ok(None);
        }
        let found = match message {
            None => Some(root),
            Some(id) => Self::slack_origin_message(&state, caller, metadata, id),
        };
        Ok(found.map(|message| (thread, message.id.clone())))
    }

    fn slack_origin_message<'a>(
        state: &'a ThreadState,
        caller: &Caller,
        metadata: &board_domain::thread::SlackImportMetadata,
        external_message: &str,
    ) -> Option<&'a board_domain::thread::Message> {
        state.messages.values().find(|message| {
            !message.is_deleted()
                && caller.authored_message(&message.author)
                && message.slack_origin.as_ref().is_some_and(|candidate| {
                    candidate.key == metadata.key
                        && candidate.origin.channel == metadata.origin.channel
                        && candidate.origin.thread == metadata.origin.thread
                        && candidate.origin.message == external_message
                })
        })
    }
}
