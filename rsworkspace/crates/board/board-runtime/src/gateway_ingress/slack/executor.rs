use anyhow::{Result, anyhow};
use board_domain::board::{ChannelPath, Principal};
use board_domain::gateway_ingress::ProviderLocation;
use board_domain::thread::{
    ActorProfile, ConnectorActor, ConnectorActorKind, ConnectorOrigin, Content, Labels, ThreadError,
};

use super::payload::SlackTimestamp;
use super::translator::{SlackActor, SlackChangeCommand, SlackCommand, SlackPostCommand};
use crate::access::actor_id;
use crate::connector_change::{ConnectorChangeInput, ConnectorMutationInput, ConnectorReaction, ConnectorTargetInput};
use crate::connector_identity::root_id;
use crate::connector_import::ConnectorPostInput;
use crate::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor, is_duplicate_event_id,
};

#[derive(Clone, Default)]
pub struct SlackExecutor;

struct RootTarget {
    thread: String,
    channel: ChannelPath,
    external_channel: String,
    external_thread: String,
}

impl SlackExecutor {
    fn channel_path(value: &str) -> Result<ChannelPath, GatewayCommandError> {
        value
            .parse()
            .map_err(|error: board_domain::board::BoardError| GatewayCommandError::retry(anyhow!(error)))
    }

    fn location(location: &ProviderLocation) -> Result<(&str, &str), GatewayCommandError> {
        match location {
            ProviderLocation::SlackChannel { team_id, channel_id } => Ok((team_id, channel_id)),
            _ => Err(GatewayCommandError::poison(anyhow!(
                "Slack command has a non-Slack location"
            ))),
        }
    }

    fn external_channel(key: &str, team: &str, channel: &str) -> String {
        format!("{key}:{team}:{channel}")
    }

    fn legacy_channel(key: &str, channel: &str) -> String {
        format!("{key}:{channel}")
    }

    fn external_thread(key: &str, team: &str, channel: &str, ts: &str) -> String {
        format!("{}:{ts}", Self::external_channel(key, team, channel))
    }

    fn legacy_thread(key: &str, channel: &str, ts: &str) -> String {
        format!("{}:{ts}", Self::legacy_channel(key, channel))
    }

    fn actor(key: &str, actor: &SlackActor) -> (String, ConnectorActor) {
        let id = format!("{key}:user:{}", actor.id);
        let display = ConnectorActor {
            handle: actor.id.clone(),
            kind: if actor.is_bot {
                ConnectorActorKind::Bot
            } else {
                ConnectorActorKind::Person
            }
            .into(),
            profile: ActorProfile {
                name: actor.id.clone(),
                avatar: None,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
        };
        (id, display)
    }

    async fn resolve_channel(
        context: &GatewayCommandContext<'_>,
        key: &str,
    ) -> Result<(ChannelPath, String), GatewayCommandError> {
        let (team, channel) = Self::location(context.location)?;
        let Principal::Workload(workload) = &context.caller.access.principal else {
            return Err(GatewayCommandError::poison(anyhow!(
                "Slack connector caller is not a workload"
            )));
        };
        let state = context
            .store
            .board_state(context.board)
            .await
            .map_err(GatewayCommandError::from_anyhow)?;
        for external in [
            Self::external_channel(key, team, channel),
            Self::legacy_channel(key, channel),
        ] {
            if let Some(channel) = state.connector_source_channel(workload, key, &external) {
                return Ok((channel.clone(), external));
            }
        }
        Err(GatewayCommandError::retry(anyhow!(
            "Slack channel {team}/{channel} has no connector source binding"
        )))
    }

    async fn resolve_root(
        context: &GatewayCommandContext<'_>,
        key: &str,
        thread_ts: &str,
    ) -> Result<Option<RootTarget>, GatewayCommandError> {
        let (team, channel) = Self::location(context.location)?;
        let new_thread = Self::external_thread(key, team, channel, thread_ts);
        if let Some((thread, _)) = context
            .store
            .find_connector_root(context.board, context.caller, &new_thread, None)
            .await
            .map_err(GatewayCommandError::from_anyhow)?
        {
            let state = context
                .store
                .thread_state(context.board, &thread)
                .await
                .map_err(GatewayCommandError::from_anyhow)?;
            let channel_path = Self::channel_path(
                state
                    .channel
                    .as_deref()
                    .ok_or_else(|| GatewayCommandError::retry(anyhow!("Slack root has no channel")))?,
            )?;
            return Ok(Some(RootTarget {
                thread,
                channel: channel_path,
                external_channel: Self::external_channel(key, team, channel),
                external_thread: new_thread,
            }));
        }

        let legacy_thread = Self::legacy_thread(key, channel, thread_ts);
        if let Some((thread, _)) = context
            .store
            .find_connector_root(context.board, context.caller, &legacy_thread, None)
            .await
            .map_err(GatewayCommandError::from_anyhow)?
        {
            let state = context
                .store
                .thread_state(context.board, &thread)
                .await
                .map_err(GatewayCommandError::from_anyhow)?;
            let channel_path = Self::channel_path(
                state
                    .channel
                    .as_deref()
                    .ok_or_else(|| GatewayCommandError::retry(anyhow!("Slack root has no channel")))?,
            )?;
            return Ok(Some(RootTarget {
                thread,
                channel: channel_path,
                external_channel: Self::legacy_channel(key, channel),
                external_thread: legacy_thread,
            }));
        }

        let legacy_thread = Self::legacy_thread(key, channel, thread_ts);
        let thread = root_id(context.caller, &legacy_thread).map_err(GatewayCommandError::from_anyhow)?;
        let state = context
            .store
            .thread_state(context.board, &thread)
            .await
            .map_err(GatewayCommandError::from_anyhow)?;
        let Some(root) = state.root().filter(|root| !root.is_deleted()) else {
            return Ok(None);
        };
        let Some(metadata) = root.slack_origin.as_option() else {
            return Ok(None);
        };
        let Some(origin) = metadata.origin.as_option() else {
            return Ok(None);
        };
        if metadata.key != key || origin.channel != Self::legacy_channel(key, channel) || origin.thread != legacy_thread
        {
            return Ok(None);
        }
        let channel_path = Self::channel_path(
            state
                .channel
                .as_deref()
                .ok_or_else(|| GatewayCommandError::retry(anyhow!("Slack root has no channel")))?,
        )?;
        Ok(Some(RootTarget {
            thread,
            channel: channel_path,
            external_channel: Self::legacy_channel(key, channel),
            external_thread: legacy_thread,
        }))
    }

    async fn resolve_message(
        context: &GatewayCommandContext<'_>,
        key: &str,
        message_ts: &str,
    ) -> Result<Option<(String, String)>, GatewayCommandError> {
        let (team, channel) = Self::location(context.location)?;
        for external in [
            Self::external_channel(key, team, channel),
            Self::legacy_channel(key, channel),
        ] {
            if let Some(found) = context
                .store
                .connector_claimed_channel_message(context.board, context.caller, key, &external, message_ts)
                .await
                .map_err(GatewayCommandError::from_anyhow)?
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn import_input<'a>(
        channel: &'a ChannelPath,
        key: &'a str,
        author: &'a str,
        display: ConnectorActor,
        content: Content,
        origin: ConnectorOrigin,
    ) -> ConnectorPostInput<'a> {
        ConnectorPostInput {
            channel,
            key,
            from: Some(key),
            id: None,
            author,
            display,
            content,
            labels: Labels::default(),
            no_sync: false,
            origin: Some(origin),
            mentioned: Default::default(),
            attachments: Vec::new(),
            links: Vec::new(),
            reply_to: None,
            after: None,
        }
    }

    async fn execute_post(
        context: GatewayCommandContext<'_>,
        post: SlackPostCommand,
    ) -> Result<(), GatewayCommandError> {
        if Self::resolve_message(&context, &post.key, &post.message_ts)
            .await?
            .is_some()
        {
            return Err(GatewayCommandError::AlreadyApplied);
        }
        let (team, channel) = Self::location(context.location)?;
        let (author, display) = Self::actor(&post.key, &post.actor);
        let content = Content {
            markdown: post.text,
            ..Default::default()
        };
        if let Some(thread_ts) = post.thread_ts.as_deref().filter(|ts| *ts != post.message_ts) {
            let Some(root) = Self::resolve_root(&context, &post.key, thread_ts).await? else {
                return Err(GatewayCommandError::retry(anyhow!(
                    "Slack reply root has not been imported"
                )));
            };
            let origin = ConnectorOrigin {
                channel: Some(root.external_channel),
                thread: root.external_thread,
                message: post.message_ts.clone(),
                subthread: None,
                context: Some(post.source_revision.clone()),
            };
            let mut input = Self::import_input(&root.channel, &post.key, &author, display, content, origin);
            input.id = Some(context.delivery_id.as_str());
            context
                .store
                .import_connector_reply_with_command_id(
                    context.board,
                    context.caller,
                    &root.thread,
                    input,
                    context.command_id,
                )
                .await
                .map_err(Self::import_error)?;
        } else {
            let (channel_path, external_channel) = Self::resolve_channel(&context, &post.key).await?;
            let origin = ConnectorOrigin {
                channel: Some(external_channel),
                thread: Self::external_thread(&post.key, team, channel, &post.message_ts),
                message: post.message_ts.clone(),
                subthread: None,
                context: Some(post.source_revision.clone()),
            };
            let mut input = Self::import_input(&channel_path, &post.key, &author, display, content, origin);
            input.id = Some(context.delivery_id.as_str());
            context
                .store
                .import_connector_root_with_command_id(context.board, context.caller, input, context.command_id)
                .await
                .map_err(Self::import_error)?;
        }
        Ok(())
    }

    fn import_error(error: anyhow::Error) -> GatewayCommandError {
        if is_duplicate_event_id(&error)
            || error.chain().any(|cause| {
                matches!(
                    cause.downcast_ref::<ThreadError>(),
                    Some(ThreadError::AlreadyApplied { .. } | ThreadError::MessageExists | ThreadError::ThreadExists)
                )
            })
        {
            GatewayCommandError::AlreadyApplied
        } else {
            GatewayCommandError::Retry(error)
        }
    }

    fn change_error(error: anyhow::Error) -> GatewayCommandError {
        if is_duplicate_event_id(&error)
            || error.chain().any(|cause| {
                matches!(
                    cause.downcast_ref::<ThreadError>(),
                    Some(
                        ThreadError::AlreadyApplied { .. }
                            | ThreadError::MessageExists
                            | ThreadError::NoChange
                            | ThreadError::Deleted
                    )
                )
            })
        {
            GatewayCommandError::AlreadyApplied
        } else {
            GatewayCommandError::Retry(error)
        }
    }

    async fn execute_change(
        context: GatewayCommandContext<'_>,
        change: SlackChangeCommand,
    ) -> Result<(), GatewayCommandError> {
        let (key, message_ts, actor) = match &change {
            SlackChangeCommand::Edit {
                key, message_ts, actor, ..
            }
            | SlackChangeCommand::Delete { key, message_ts, actor }
            | SlackChangeCommand::React {
                key, message_ts, actor, ..
            } => (key.clone(), message_ts.clone(), actor.clone()),
        };
        let Some((thread, message)) = Self::resolve_message(&context, &key, &message_ts).await? else {
            return match change {
                SlackChangeCommand::React { .. } => Ok(()),
                _ => Err(GatewayCommandError::retry(anyhow!(
                    "Slack target message has not been imported"
                ))),
            };
        };
        let observed = context
            .store
            .observe_thread(context.board, &thread)
            .await
            .map_err(GatewayCommandError::from_anyhow)?;
        let position = observed.position;
        let state = observed.state;
        let Some(current) = state.message(&message) else {
            return match change {
                SlackChangeCommand::React { .. } => Ok(()),
                _ => Err(GatewayCommandError::retry(anyhow!(
                    "Slack target message has not been imported"
                ))),
            };
        };
        let (author, display) = Self::actor(&key, &actor);
        match change {
            SlackChangeCommand::Edit {
                text, source_revision, ..
            } => {
                if current.is_deleted() {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                if current
                    .content
                    .as_option()
                    .is_some_and(|content| content.markdown == text)
                {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let incoming = SlackTimestamp::parse(&source_revision);
                let stored = current
                    .sync_import
                    .as_option()
                    .and_then(|metadata| metadata.origin.as_option())
                    .and_then(|origin| origin.context.as_deref())
                    .and_then(SlackTimestamp::parse);
                if let (Some(incoming), Some(stored)) = (incoming.as_ref(), stored.as_ref())
                    && incoming <= stored
                {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let source_context = current
                    .sync_import
                    .as_option()
                    .and_then(|metadata| metadata.origin.as_option())
                    .map(|_| source_revision.clone());
                let input = ConnectorChangeInput {
                    source_context,
                    key: &key,
                    from: Some(&key),
                    author: &author,
                    display,
                    target: ConnectorTargetInput::NativeMessage {
                        thread: &thread,
                        message: &message,
                    },
                    change: ConnectorMutationInput::Edit {
                        content: Content {
                            markdown: text,
                            ..Default::default()
                        },
                        revision: None,
                        mentioned: Default::default(),
                    },
                };
                context
                    .store
                    .change_connector_message_with_command_id(
                        context.board,
                        context.caller,
                        input,
                        context.command_id,
                        position,
                    )
                    .await
                    .map_err(Self::change_error)?;
            }
            SlackChangeCommand::Delete { .. } => {
                if current.is_deleted() {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let input = ConnectorChangeInput {
                    source_context: None,
                    key: &key,
                    from: Some(&key),
                    author: &author,
                    display,
                    target: ConnectorTargetInput::NativeMessage {
                        thread: &thread,
                        message: &message,
                    },
                    change: ConnectorMutationInput::Delete { revision: None },
                };
                context
                    .store
                    .change_connector_message_with_command_id(
                        context.board,
                        context.caller,
                        input,
                        context.command_id,
                        position,
                    )
                    .await
                    .map_err(Self::change_error)?;
            }
            SlackChangeCommand::React { emoji, remove, .. } => {
                let actor = actor_id(&context.caller.access.principal, Some(&author));
                let reacted = state
                    .conversation()
                    .reactions
                    .iter()
                    .find(|saved| saved.message_id == message)
                    .and_then(|saved| saved.reactions.iter().find(|entry| entry.content == emoji))
                    .and_then(|entry| entry.actors.as_option())
                    .is_some_and(|actors| actors.contains(&actor));
                if reacted != remove {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let input = ConnectorChangeInput {
                    source_context: None,
                    key: &key,
                    from: Some(&key),
                    author: &author,
                    display,
                    target: ConnectorTargetInput::NativeMessage {
                        thread: &thread,
                        message: &message,
                    },
                    change: ConnectorMutationInput::React {
                        emoji: {
                            let emoji: board_domain::emoji::Emoji = emoji
                                .try_into()
                                .map_err(|error: ThreadError| GatewayCommandError::poison(anyhow!(error)))?;
                            emoji
                        },
                        change: if remove {
                            ConnectorReaction::Remove
                        } else {
                            ConnectorReaction::Add
                        },
                    },
                };
                context
                    .store
                    .change_connector_message_with_command_id(
                        context.board,
                        context.caller,
                        input,
                        context.command_id,
                        position,
                    )
                    .await
                    .map_err(Self::change_error)?;
            }
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl GatewayCommandExecutor<SlackCommand> for SlackExecutor {
    async fn execute(
        &self,
        command: SlackCommand,
        context: GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        match command {
            SlackCommand::Post(post) => Self::execute_post(context, post).await,
            SlackCommand::Change(change) => Self::execute_change(context, change).await,
        }
    }
}
