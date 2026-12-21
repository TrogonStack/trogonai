use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use board_domain::board::{ChannelPath, Principal};
use board_domain::gateway_ingress::ProviderLocation;
use board_domain::thread::{
    ActorProfile, ConnectorActor, ConnectorActorKind, ConnectorLink, ConnectorOrigin, Content, Labels, Message,
    ThreadError,
};

use super::constants::LINKS_REVISION_SEPARATOR;
use super::content::SlackLink;
use super::payload::SlackTimestamp;
use super::translator::{SlackActor, SlackChangeCommand, SlackCommand, SlackPostCommand};
use crate::access::actor_id;
use crate::connector_change::{ConnectorChangeInput, ConnectorMutationInput, ConnectorReaction, ConnectorTargetInput};
use crate::connector_import::{ConnectorPostInput, rewrite_mentions};
use crate::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor, is_duplicate_event_id,
};

#[derive(Clone, Default)]
pub struct SlackExecutor;

/// The source context a Slack message keeps: the revision of the last edit
/// applied and, once its links changed, the revision of that change. Edits and
/// link changes are ordered apart, since an unfurl moves the links without
/// touching the edit time.
pub struct SourceRevisions<'a> {
    edit: &'a str,
    links: Option<&'a str>,
}

impl<'a> SourceRevisions<'a> {
    fn of(message: &'a Message) -> Option<Self> {
        let context = message
            .sync_import
            .as_option()
            .and_then(|metadata| metadata.origin.as_option())
            .and_then(|origin| origin.context.as_deref())?;
        Some(match context.split_once(LINKS_REVISION_SEPARATOR) {
            Some((edit, links)) => Self {
                edit,
                links: Some(links),
            },
            None => Self {
                edit: context,
                links: None,
            },
        })
    }

    /// The edit revision of a Slack source context, for read models that must
    /// not expose the links revision. A value that is not a Slack
    /// `<edit ts>[/<links ts>]` context belongs to another connector and is
    /// returned as `None`.
    pub fn edit_revision(context: &'a str) -> Option<&'a str> {
        let revisions = match context.split_once(LINKS_REVISION_SEPARATOR) {
            Some((edit, links)) => Self {
                edit,
                links: Some(links),
            },
            None => Self {
                edit: context,
                links: None,
            },
        };
        let valid = revisions.edit().is_some()
            && revisions
                .links
                .is_none_or(|links| SlackTimestamp::parse(links).is_some());
        valid.then_some(revisions.edit)
    }

    fn edit(&self) -> Option<SlackTimestamp> {
        SlackTimestamp::parse(self.edit)
    }

    /// The newest revision the links already reflect: every edit event restates
    /// the links too, so the last edit bounds them as well.
    fn links(&self) -> Option<SlackTimestamp> {
        let links = self.links.and_then(SlackTimestamp::parse);
        self.edit().into_iter().chain(links).max()
    }

    fn with_edit(&self, edit: &str) -> String {
        Self::format(edit, self.links)
    }

    fn with_links(&self, links: &str) -> String {
        Self::format(self.edit, Some(links))
    }

    fn format(edit: &str, links: Option<&str>) -> String {
        match links {
            Some(links) => format!("{edit}{LINKS_REVISION_SEPARATOR}{links}"),
            None => edit.to_owned(),
        }
    }
}

struct RootTarget {
    thread: String,
    channel: ChannelPath,
}

impl SlackExecutor {
    fn edit_revision_advances(message: &Message, source_revision: &str) -> bool {
        let incoming = SlackTimestamp::parse(source_revision);
        let stored = SourceRevisions::of(message).and_then(|revisions| revisions.edit());
        match (incoming, stored) {
            (Some(incoming), Some(stored)) => incoming > stored,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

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

    fn external_thread(key: &str, team: &str, channel: &str, ts: &str) -> String {
        format!("{}:{ts}", Self::external_channel(key, team, channel))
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

    /// The Board profiles for the Slack users a message mentions. Slack events
    /// carry only user ids, so the id stands in for the name until someone renames it.
    fn mentioned(key: &str, users: &[String]) -> BTreeMap<String, ConnectorActor> {
        users
            .iter()
            .map(|user| {
                Self::actor(
                    key,
                    &SlackActor {
                        id: user.clone(),
                        is_bot: false,
                    },
                )
            })
            .collect()
    }

    /// The links as Board stores them, naming the Board message for each
    /// linked Slack message this connector already imported.
    async fn resolve_links(
        context: &GatewayCommandContext<'_>,
        key: &str,
        links: Vec<SlackLink>,
    ) -> Result<Vec<ConnectorLink>, GatewayCommandError> {
        let (team, _) = Self::location(context.location)?;
        let mut resolved = Vec::with_capacity(links.len());
        for link in links {
            let message = context
                .store
                .connector_claimed_channel_message(
                    context.board,
                    context.caller,
                    key,
                    &Self::external_channel(key, team, &link.channel),
                    &link.message_ts,
                )
                .await
                .map_err(GatewayCommandError::from_anyhow)?
                .map(|(_, message)| message);
            resolved.push(ConnectorLink {
                url: link.url,
                message,
                snapshot: link.snapshot.into(),
                unavailable: None,
            });
        }
        Ok(resolved)
    }

    async fn resolve_channel(
        context: &GatewayCommandContext<'_>,
        key: &str,
    ) -> Result<ChannelPath, GatewayCommandError> {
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
        state
            .connector_source_channel(workload, key, &Self::external_channel(key, team, channel))
            .cloned()
            .ok_or_else(|| {
                GatewayCommandError::retry(anyhow!(
                    "Slack channel {team}/{channel} has no connector source binding"
                ))
            })
    }

    async fn resolve_root(
        context: &GatewayCommandContext<'_>,
        key: &str,
        thread_ts: &str,
    ) -> Result<Option<RootTarget>, GatewayCommandError> {
        let (team, channel) = Self::location(context.location)?;
        let external_thread = Self::external_thread(key, team, channel, thread_ts);
        let Some((thread, _)) = context
            .store
            .find_connector_root(context.board, context.caller, &external_thread, None)
            .await
            .map_err(GatewayCommandError::from_anyhow)?
        else {
            return Ok(None);
        };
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
        Ok(Some(RootTarget {
            thread,
            channel: channel_path,
        }))
    }

    async fn resolve_message(
        context: &GatewayCommandContext<'_>,
        key: &str,
        message_ts: &str,
    ) -> Result<Option<(String, String)>, GatewayCommandError> {
        let (team, channel) = Self::location(context.location)?;
        context
            .store
            .connector_claimed_channel_message(
                context.board,
                context.caller,
                key,
                &Self::external_channel(key, team, channel),
                message_ts,
            )
            .await
            .map_err(GatewayCommandError::from_anyhow)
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
            mentioned: BTreeMap::new(),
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
        let mentioned = Self::mentioned(&post.key, &post.mentions);
        let links = Self::resolve_links(&context, &post.key, post.links).await?;
        if let Some(thread_ts) = post.thread_ts.as_deref().filter(|ts| *ts != post.message_ts) {
            let Some(root) = Self::resolve_root(&context, &post.key, thread_ts).await? else {
                return Err(GatewayCommandError::retry(anyhow!(
                    "Slack reply root has not been imported"
                )));
            };
            let origin = ConnectorOrigin {
                channel: Some(Self::external_channel(&post.key, team, channel)),
                thread: Self::external_thread(&post.key, team, channel, thread_ts),
                message: post.message_ts.clone(),
                subthread: None,
                context: Some(post.source_revision.clone()),
            };
            let mut input = Self::import_input(&root.channel, &post.key, &author, display, content, origin);
            input.id = Some(context.delivery_id.as_str());
            input.mentioned = mentioned;
            input.links = links;
            context
                .store
                .import_connector_reply_with_command_id(
                    context.board,
                    context.caller,
                    &root.thread,
                    input,
                    post.files,
                    context.command_id,
                )
                .await
                .map_err(Self::import_error)?;
        } else {
            let channel_path = Self::resolve_channel(&context, &post.key).await?;
            let origin = ConnectorOrigin {
                channel: Some(Self::external_channel(&post.key, team, channel)),
                thread: Self::external_thread(&post.key, team, channel, &post.message_ts),
                message: post.message_ts.clone(),
                subthread: None,
                context: Some(post.source_revision.clone()),
            };
            let mut input = Self::import_input(&channel_path, &post.key, &author, display, content, origin);
            input.id = Some(context.delivery_id.as_str());
            input.mentioned = mentioned;
            input.links = links;
            context
                .store
                .import_connector_root_with_command_id(
                    context.board,
                    context.caller,
                    input,
                    post.files,
                    context.command_id,
                )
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
            | SlackChangeCommand::Links {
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
                text,
                source_revision,
                mentions,
                ..
            } => {
                if current.is_deleted() {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let mentioned = Self::mentioned(&key, &mentions);
                let (stored_text, _) = rewrite_mentions(context.caller, &key, &text, mentioned.clone())
                    .map_err(GatewayCommandError::poison)?;
                if current
                    .content
                    .as_option()
                    .is_some_and(|content| content.markdown == stored_text)
                    && !Self::edit_revision_advances(current, &source_revision)
                {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let incoming = SlackTimestamp::parse(&source_revision);
                let revisions = SourceRevisions::of(current);
                let stored = revisions.as_ref().and_then(SourceRevisions::edit);
                if let (Some(incoming), Some(stored)) = (incoming.as_ref(), stored.as_ref())
                    && incoming <= stored
                {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let source_context = match &revisions {
                    Some(revisions) => Some(revisions.with_edit(&source_revision)),
                    None => current
                        .sync_import
                        .as_option()
                        .and_then(|metadata| metadata.origin.as_option())
                        .map(|_| source_revision.clone()),
                };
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
                        mentioned,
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
            SlackChangeCommand::Links {
                links, source_revision, ..
            } => {
                if current.is_deleted() {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let incoming = SlackTimestamp::parse(&source_revision);
                let revisions = SourceRevisions::of(current);
                let stored = revisions.as_ref().and_then(SourceRevisions::links);
                // A change event older than the links already applied restates stale links.
                if let (Some(incoming), Some(stored)) = (incoming.as_ref(), stored.as_ref())
                    && incoming < stored
                {
                    return Err(GatewayCommandError::AlreadyApplied);
                }
                let links = Self::resolve_links(&context, &key, links).await?;
                if current.connector_links() == links.as_slice() {
                    // Equal links still advance the stored links revision, so a
                    // retried older change cannot apply over it.
                    let advances = match (incoming.as_ref(), stored.as_ref()) {
                        (Some(incoming), Some(stored)) => incoming > stored,
                        (Some(_), None) => revisions.is_some(),
                        (None, _) => false,
                    };
                    if !advances {
                        return Err(GatewayCommandError::AlreadyApplied);
                    }
                }
                let source_context = revisions.map(|revisions| revisions.with_links(&source_revision));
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
                    change: ConnectorMutationInput::Links { links },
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
