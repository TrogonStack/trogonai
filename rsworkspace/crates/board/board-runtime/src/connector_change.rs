use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use board_domain::{
    board::ChannelPath,
    emoji::Emoji,
    thread::{
        ConnectorActor, ConnectorLink, Content, ThreadAction, ThreadCommand, ThreadError, ThreadEvent, ThreadState,
    },
};

use crate::{
    Family, Store,
    access::{AccessError, Caller},
    connector_admission::ConnectorIntake,
    connector_import::rewrite_mentions,
    connector_write::ConnectorWriteIds,
    constants::SOURCE_REVISION_HEADER,
    thread_revision::is_revision_conflict,
};
use trogon_decider_runtime::{CommandId, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamRead};

pub enum ConnectorTargetInput<'a> {
    Message(&'a str),
    NativeMessage { thread: &'a str, message: &'a str },
    Origin { thread: &'a str, message: &'a str },
    RootOrigin(&'a str),
}

pub enum ConnectorReaction {
    Add,
    Remove,
}

pub enum ConnectorMutationInput {
    Edit {
        content: Content,
        revision: Option<u64>,
        mentioned: BTreeMap<String, ConnectorActor>,
    },
    Delete {
        revision: Option<u64>,
    },
    React {
        emoji: Emoji,
        change: ConnectorReaction,
    },
    Labels {
        changes: BTreeMap<String, Option<String>>,
        expected: BTreeMap<String, Option<String>>,
    },
    Links {
        links: Vec<ConnectorLink>,
    },
}

pub struct ConnectorChangeInput<'a> {
    pub key: &'a str,
    pub from: Option<&'a str>,
    pub author: &'a str,
    pub display: ConnectorActor,
    pub target: ConnectorTargetInput<'a>,
    pub change: ConnectorMutationInput,
}

struct Located {
    thread: String,
    message: String,
    channel: ChannelPath,
    state: ThreadState,
}

impl Store {
    async fn connector_change_target(
        &self,
        board: &str,
        caller: &Caller,
        input: &ConnectorChangeInput<'_>,
    ) -> Result<Option<Located>> {
        let namespace = format!("{}:", input.key);
        let mut confirmed = None;
        let thread = match &input.target {
            ConnectorTargetInput::Message(id) => {
                ensure!(
                    crate::valid_id(id, "thr-") || crate::valid_id(id, "msg-"),
                    crate::InvalidRequest("invalid connector message")
                );
                match self.resolve_thread_id(board, &caller.access, id).await {
                    Ok(thread) => thread,
                    Err(error) if matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::NoMessage)) => {
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
            ConnectorTargetInput::NativeMessage { thread, message } => {
                ensure!(
                    crate::valid_id(thread, "thr-")
                        && (crate::valid_id(message, "thr-") || crate::valid_id(message, "msg-")),
                    crate::InvalidRequest("invalid connector message")
                );
                confirmed = Some((*message).to_owned());
                (*thread).to_owned()
            }
            ConnectorTargetInput::Origin { thread, message } => {
                ensure!(
                    thread.strip_prefix(&namespace).is_some_and(|tail| !tail.is_empty())
                        && (3..=300).contains(&thread.encode_utf16().count())
                        && (1..=300).contains(&message.encode_utf16().count())
                        && !thread.contains('\0')
                        && !message.contains('\0'),
                    crate::InvalidRequest("invalid connector origin")
                );
                if let Some((native, message)) = self
                    .connector_claimed_message(board, caller, input.key, thread, message)
                    .await?
                {
                    confirmed = Some(message);
                    native
                } else if let Some(native) = self.connector_claimed_thread(board, caller, input.key, thread).await? {
                    native
                } else {
                    crate::slack_import::root_id(caller, thread)?
                }
            }
            ConnectorTargetInput::RootOrigin(thread) => {
                ensure!(
                    thread.strip_prefix(&namespace).is_some_and(|tail| !tail.is_empty())
                        && (3..=300).contains(&thread.encode_utf16().count())
                        && !thread.contains('\0'),
                    crate::InvalidRequest("invalid connector origin")
                );
                if let Some(native) = self.connector_claimed_thread(board, caller, input.key, thread).await? {
                    confirmed = Some(native.clone());
                    native
                } else {
                    crate::slack_import::root_id(caller, thread)?
                }
            }
        };
        let state = self.thread_state(board, &thread).await?;
        let Some(channel) = state.channel.as_deref() else {
            ensure!(confirmed.is_none(), AccessError::Denied);
            return Ok(None);
        };
        let channel: ChannelPath = channel.parse()?;
        self.authorize_connector(board, caller, &channel, input.key).await?;
        let message = if let Some(id) = &confirmed {
            Some(
                state
                    .message(id)
                    .ok_or(crate::connector_delivery::ConnectorDeliveryError::Unavailable)?,
            )
        } else {
            match &input.target {
                ConnectorTargetInput::Message(id) => state.message(id),
                ConnectorTargetInput::NativeMessage { .. } => None,
                ConnectorTargetInput::Origin {
                    thread: external,
                    message: wanted,
                } => state.messages().find(|message| {
                    message.sync_import.as_option().is_some_and(|metadata| {
                        metadata.key.as_option().is_some_and(|key| key.value == input.key)
                            && metadata.origin.as_option().is_some_and(|origin| {
                                (origin.thread() == *external || origin.subthread() == Some(*external))
                                    && origin.message() == *wanted
                            })
                    }) || message.slack_origin.as_option().is_some_and(|metadata| {
                        metadata.key == input.key
                            && metadata.origin.thread == *external
                            && metadata.origin.message == *wanted
                    })
                }),
                ConnectorTargetInput::RootOrigin(external) => state.root().filter(|message| {
                    message.sync_import.as_option().is_some_and(|metadata| {
                        metadata.key.as_option().is_some_and(|key| key.value == input.key)
                            && metadata.origin.as_option().is_some_and(|origin| {
                                origin.thread() == *external || origin.subthread() == Some(*external)
                            })
                    }) || message
                        .slack_origin
                        .as_option()
                        .is_some_and(|metadata| metadata.key == input.key && metadata.origin.thread == *external)
                }),
            }
        };
        let Some(message) = message else {
            return Ok(None);
        };
        let own_import = caller.authored_message(&message.author)
            && (message
                .sync_import
                .as_option()
                .is_some_and(|metadata| metadata.key.as_option().is_some_and(|key| key.value == input.key))
                || message
                    .slack_origin
                    .as_option()
                    .is_some_and(|metadata| metadata.key == input.key));
        let own_copy = match &caller.access.principal {
            board_domain::board::Principal::Workload(owner) => {
                let owner = trogonai_proto::board::v1::PrincipalId {
                    value: owner.as_str().to_owned(),
                };
                state
                    .connector_delivery()
                    .copies(&owner, &message.id)
                    .keys()
                    .any(|target| target.key() == input.key)
            }
            _ => false,
        };
        let native_callback = matches!(
            input.target,
            ConnectorTargetInput::Message(_) | ConnectorTargetInput::NativeMessage { .. }
        ) && matches!(
            input.change,
            ConnectorMutationInput::React { .. }
                | ConnectorMutationInput::Labels { .. }
                | ConnectorMutationInput::Links { .. }
        );
        ensure!(
            confirmed.is_some() || own_import || own_copy || native_callback,
            AccessError::Denied
        );
        Ok(Some(Located {
            thread,
            message: message.id.clone(),
            channel,
            state,
        }))
    }

    pub async fn change_connector_message(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorChangeInput<'_>,
    ) -> Result<Option<String>> {
        Box::pin(self.change_connector_message_scoped(board, caller, input, None, ConnectorWriteIds::default())).await
    }

    pub async fn change_connector_message_with_command_id(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorChangeInput<'_>,
        command_id: CommandId,
        source_revision: Option<&str>,
    ) -> Result<Option<String>> {
        Box::pin(self.change_connector_message_scoped(
            board,
            caller,
            input,
            None,
            ConnectorWriteIds {
                command_id: Some(command_id),
                source_revision,
            },
        ))
        .await
    }

    pub(crate) async fn change_connector_message_scoped(
        &self,
        board: &str,
        caller: &Caller,
        input: ConnectorChangeInput<'_>,
        intake: Option<&ConnectorIntake>,
        ids: ConnectorWriteIds<'_>,
    ) -> Result<Option<String>> {
        let key = self.authorize_connector_owner(board, caller, input.key).await?;
        let namespace = format!("{}:", key.as_str());
        ensure!(
            input
                .author
                .strip_prefix(&namespace)
                .is_some_and(|tail| !tail.is_empty())
                && !input.author.contains('\0')
                && input.from.is_none_or(|from| from == key.as_str()),
            AccessError::Denied
        );
        let profiled = Caller {
            profile: Some(input.author.into()),
            profile_details: Some(input.display.profile().clone()),
            ..caller.clone()
        };
        let requested_revision = match &input.change {
            ConnectorMutationInput::Edit { revision, .. } | ConnectorMutationInput::Delete { revision } => *revision,
            _ => None,
        };
        for _ in 0..crate::constants::THREAD_WRITE_ATTEMPTS {
            if let Some(intake) = intake {
                self.refresh_connector_intake(board, caller, intake).await?;
            }
            let Some(located) = self.connector_change_target(board, caller, &input).await? else {
                return Ok(None);
            };
            if let Some(intake) = intake {
                ensure!(&located.channel == intake.channel(), AccessError::Denied);
            }
            let message = located
                .state
                .message(&located.message)
                .context(ThreadError::NoMessage)?;
            ensure!(!located.state.conversation().locked, ThreadError::Locked);
            if matches!(
                input.target,
                ConnectorTargetInput::Message(_) | ConnectorTargetInput::NativeMessage { .. }
            ) && matches!(
                input.change,
                ConnectorMutationInput::Edit { .. } | ConnectorMutationInput::Delete { .. }
            ) {
                ensure!(profiled.authored_message(&message.author), AccessError::Denied);
            }
            let history = if requested_revision.is_some()
                || (message.id == located.thread
                    && located.state.task().is_some()
                    && matches!(input.change, ConnectorMutationInput::Edit { .. }))
            {
                let history = self.read_thread_history(board, &profiled, &located.thread).await?;
                if !history
                    .state
                    .message(&located.message)
                    .is_some_and(|current| current.revision == message.revision)
                {
                    continue;
                }
                ensure!(
                    requested_revision.is_none_or(|revision| history
                        .messages
                        .get(&located.message)
                        .is_some_and(|current| current.revision == revision)),
                    ThreadError::RevisionConflict
                );
                Some(history)
            } else {
                None
            };
            if message.is_deleted() {
                if let Some(intake) = intake {
                    self.refresh_connector_intake(board, caller, intake).await?;
                }
                return match input.change {
                    ConnectorMutationInput::Delete { .. } | ConnectorMutationInput::Links { .. } => {
                        Ok(Some(located.message))
                    }
                    _ => Err(ThreadError::Deleted.into()),
                };
            }
            let mut mentioned = BTreeMap::new();
            let action = match &input.change {
                ConnectorMutationInput::Edit {
                    content,
                    mentioned: candidates,
                    ..
                } => {
                    ensure!(
                        content.attachments.is_empty()
                            && content.markdown.encode_utf16().count() <= 10000
                            && candidates.len() <= 50,
                        crate::InvalidRequest("invalid connector edit")
                    );
                    let original = message.content.as_option().context(ThreadError::NoMessage)?;
                    ensure!(
                        original.blocks.is_empty() || !content.blocks.is_empty(),
                        crate::InvalidRequest("connector edit would remove native blocks")
                    );
                    let (markdown, introduced) =
                        rewrite_mentions(caller, key.as_str(), &content.markdown, candidates.clone())?;
                    mentioned = introduced;
                    let mut content = content.clone();
                    content.markdown = markdown;
                    if original.markdown == content.markdown && original.blocks == content.blocks {
                        if let Some(intake) = intake {
                            self.refresh_connector_intake(board, caller, intake).await?;
                        }
                        return Ok(Some(located.message));
                    }
                    if message.id == located.thread && located.state.task().is_some() {
                        let history = history.as_ref().context(ThreadError::NoTask)?;
                        if !profiled.authored_message(&history.task_origin.as_ref().context(ThreadError::NoTask)?.actor)
                        {
                            ThreadAction::EditTaskRoot {
                                id: message.id.clone(),
                                if_revision: message.revision,
                                content,
                            }
                        } else {
                            ThreadAction::Edit {
                                id: message.id.clone(),
                                if_revision: Some(message.revision),
                                content,
                            }
                        }
                    } else {
                        ThreadAction::Edit {
                            id: message.id.clone(),
                            if_revision: Some(message.revision),
                            content,
                        }
                    }
                }
                ConnectorMutationInput::Delete { .. } => ThreadAction::Delete {
                    id: message.id.clone(),
                    if_revision: Some(message.revision),
                },
                ConnectorMutationInput::React { emoji, change } => ThreadAction::React {
                    message: message.id.clone(),
                    emoji: emoji.clone(),
                    remove: matches!(change, ConnectorReaction::Remove),
                },
                ConnectorMutationInput::Labels { changes, expected } => ThreadAction::VercelLabels {
                    id: message.id.clone(),
                    changes: changes.clone(),
                    expected: expected.clone(),
                },
                ConnectorMutationInput::Links { links } => {
                    ensure!(links.len() <= 10, crate::InvalidRequest("too many connector links"));
                    ThreadAction::ConnectorLinks {
                        id: message.id.clone(),
                        links: links.clone(),
                    }
                }
            };
            self.schemas.check_action(&action).await?;
            let reconcile = matches!(action, ThreadAction::EditTaskRoot { .. } | ThreadAction::Delete { .. });
            let command = ThreadCommand {
                can_write_locked: false,
                actor_is_workload: true,
                actor_profile: profiled.actor_profile(),
                thread_id: located.thread.clone(),
                actor: profiled.actor(),
                idempotency_key: None,
                action: ThreadAction::ImportConnectorChange {
                    channel: located.channel.clone(),
                    action: Box::new(action),
                    from: input.from.map(|_| trogonai_proto::board::threads::v1::ConnectorKey {
                        value: key.as_str().to_owned(),
                    }),
                    author: input.display.clone(),
                    mentioned,
                },
            };
            self.authorize_connector(board, caller, &located.channel, key.as_str())
                .await?;
            let seen = self.observe_thread(board, &command.thread_id).await?;
            match seen.state.decide(&command) {
                Ok(_) => {}
                Err(ThreadError::NoChange) => {
                    if let Some(intake) = intake {
                        self.verify_connector_intake_command(board, caller, intake, &command)
                            .await?;
                    }
                    return Ok(Some(located.message));
                }
                Err(error) => return Err(error.into()),
            }
            if let Some(intake) = intake {
                self.verify_connector_intake_command(board, caller, intake, &command)
                    .await?;
            }
            match Box::pin(self.commit_thread_with_ids(board, &command, &seen, ids)).await {
                Ok(_) => {
                    if reconcile {
                        Box::pin(self.reconcile_task_work(board, &located.thread, &command.actor)).await?;
                    }
                    return Ok(Some(located.message));
                }
                Err(error) if is_revision_conflict(&error) => {}
                Err(error) if matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::NoChange)) => {
                    return Ok(Some(located.message));
                }
                Err(error) => return Err(error),
            }
        }
        Err(ThreadError::RevisionConflict.into())
    }

    /// Latest source revision recorded for a connector message in its thread
    /// history. Source revisions are opaque to Board; the source interprets
    /// them when deciding whether a change is stale.
    pub(crate) async fn connector_source_revision(
        &self,
        board: &str,
        thread: &str,
        message: &str,
    ) -> Result<Option<String>> {
        let adapter = self.aggregate(board, Family::Thread)?;
        let history = adapter
            .read_stream(ReadStreamRequest {
                stream_id: thread,
                from: ReadFrom::Beginning,
            })
            .await?;
        for record in history.events.into_iter().rev() {
            let Some(revision) = record.event.headers.get_str(SOURCE_REVISION_HEADER) else {
                continue;
            };
            if let EventDecodeOutcome::Decoded(event) = record.decode::<ThreadEvent>()?
                && event.message().is_some_and(|candidate| candidate.id == message)
            {
                return Ok(Some(revision.to_owned()));
            }
        }
        Ok(None)
    }
}
