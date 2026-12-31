use anyhow::anyhow;
use board_domain::emoji::Emoji;
use board_domain::gateway_ingress::ProviderLocation;

use trogonai_board_threads_proto::threads::v1::Attachment;

use super::config::SlackSourceConfig;
use super::content::{SlackContent, SlackLink};
use super::payload::{SlackEnvelope, SlackEvent, SlackMessageEvent, SlackReactionEvent, SlackTimestamp};
use crate::gateway_ingress::{GatewayDelivery, GatewayFailure, GatewayTranslator, TranslatedCommand};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlackActor {
    pub id: String,
    pub is_bot: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlackPostCommand {
    pub key: String,
    pub message_ts: String,
    pub thread_ts: Option<String>,
    pub actor: SlackActor,
    pub text: String,
    pub source_revision: String,
    /// Slack user ids the text mentions as `@[{key}:user:{id}]`.
    pub mentions: Vec<String>,
    pub links: Vec<SlackLink>,
    pub files: Vec<Attachment>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SlackChangeCommand {
    Edit {
        key: String,
        message_ts: String,
        actor: SlackActor,
        text: String,
        source_revision: String,
        mentions: Vec<String>,
    },
    /// Replaces the Slack messages a message links to, such as when Slack
    /// adds an unfurl after the message lands. `source_revision` is the ts of
    /// the change event, which orders link changes that never touch the edit time.
    Links {
        key: String,
        message_ts: String,
        actor: SlackActor,
        links: Vec<SlackLink>,
        source_revision: String,
    },
    Delete {
        key: String,
        message_ts: String,
        actor: SlackActor,
    },
    React {
        key: String,
        message_ts: String,
        actor: SlackActor,
        emoji: String,
        remove: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SlackCommand {
    Post(SlackPostCommand),
    Change(SlackChangeCommand),
}

#[derive(Clone)]
pub struct SlackTranslator {
    config: SlackSourceConfig,
}

impl SlackTranslator {
    pub fn new(config: SlackSourceConfig) -> Self {
        Self { config }
    }

    fn team(
        &self,
        delivery: &GatewayDelivery,
        envelope: &SlackEnvelope,
    ) -> Result<(String, super::config::SlackTeamConfig), GatewayFailure> {
        let team_id = envelope
            .team_id
            .clone()
            .or_else(|| {
                delivery
                    .headers
                    .get("X-Slack-Team-Id")
                    .map(|value| value.as_str().to_owned())
            })
            .filter(|team_id| team_id != "unknown")
            .ok_or_else(|| GatewayFailure::poison(anyhow!("Slack event has no team id")))?;
        let team = self
            .config
            .team(&delivery.integration, &team_id)
            .cloned()
            .ok_or_else(|| {
                GatewayFailure::poison(anyhow!(
                    "no Slack source config for integration {} team {team_id}",
                    delivery.integration
                ))
            })?;
        Ok((team_id, team))
    }

    fn location(team_id: &str, channel_id: &str) -> Result<ProviderLocation, GatewayFailure> {
        ProviderLocation::slack_channel(team_id, channel_id).map_err(|error| GatewayFailure::poison(anyhow!(error)))
    }

    fn timestamp(value: &str, field: &str) -> Result<SlackTimestamp, GatewayFailure> {
        SlackTimestamp::parse(value).ok_or_else(|| GatewayFailure::poison(anyhow!("invalid Slack {field} timestamp")))
    }

    fn actor(user: Option<&str>, bot_id: Option<&str>) -> Option<SlackActor> {
        user.map(|id| SlackActor {
            id: id.to_owned(),
            is_bot: bot_id.is_some(),
        })
        .or_else(|| {
            bot_id.map(|id| SlackActor {
                id: id.to_owned(),
                is_bot: true,
            })
        })
    }

    fn translate_message(
        &self,
        delivery: &GatewayDelivery,
        envelope: &SlackEnvelope,
        event: &SlackMessageEvent,
    ) -> Result<Vec<TranslatedCommand<SlackCommand>>, GatewayFailure> {
        let (team_id, team) = self.team(delivery, envelope)?;
        if event.is_bot_echo(&team) {
            return Ok(Vec::new());
        }
        let key = team.connector_key().to_owned();
        match event.subtype.as_deref() {
            Some("message_changed") => {
                let message = event
                    .message
                    .as_deref()
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_changed has no message")))?;
                let channel = event
                    .channel
                    .as_deref()
                    .or(message.channel.as_deref())
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_changed has no channel")))?;
                // Slack deletes a parent that still has replies by turning it into a
                // tombstone, and sends no message_deleted for it. Board deletes only that
                // message, so its replies stay.
                if message.subtype.as_deref() == Some("tombstone") {
                    let actor = event
                        .previous_message
                        .as_deref()
                        .and_then(|previous| Self::actor(previous.user.as_deref(), previous.bot_id.as_deref()))
                        .or_else(|| Self::actor(message.user.as_deref(), message.bot_id.as_deref()))
                        .ok_or_else(|| GatewayFailure::poison(anyhow!("tombstone has no author")))?;
                    let message_ts = Self::timestamp(
                        message
                            .ts
                            .as_deref()
                            .ok_or_else(|| GatewayFailure::poison(anyhow!("tombstone has no ts")))?,
                        "tombstone",
                    )?;
                    return Ok(vec![TranslatedCommand::new(
                        Self::location(&team_id, channel)?,
                        SlackCommand::Change(SlackChangeCommand::Delete {
                            key,
                            message_ts: message_ts.as_str().to_owned(),
                            actor,
                        }),
                    )]);
                }
                let actor = Self::actor(message.user.as_deref(), message.bot_id.as_deref())
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_changed has no author")))?;
                let message_ts = Self::timestamp(
                    message
                        .ts
                        .as_deref()
                        .ok_or_else(|| GatewayFailure::poison(anyhow!("message_changed has no ts")))?,
                    "message",
                )?;
                let revision = message
                    .edited
                    .as_ref()
                    .map(|edited| edited.ts.as_str())
                    .or(event.event_ts.as_deref())
                    .unwrap_or_else(|| message_ts.as_str());
                let source_revision = Self::timestamp(revision, "edited")?.as_str().to_owned();
                let links_revision = event
                    .event_ts
                    .as_deref()
                    .or_else(|| message.edited.as_ref().map(|edited| edited.ts.as_str()))
                    .unwrap_or_else(|| message_ts.as_str());
                let links_revision = Self::timestamp(links_revision, "event")?.as_str().to_owned();
                let location = Self::location(&team_id, channel)?;
                let content = SlackContent::of(&key, &team_id, message);
                // An unfurl or a file update rewrites the message without touching its text
                // or edit time; only its links can have changed.
                let edited = event.previous_message.as_deref().is_none_or(|previous| {
                    previous.text != message.text
                        || previous.edited.as_ref().map(|edited| edited.ts.as_str())
                            != message.edited.as_ref().map(|edited| edited.ts.as_str())
                });
                let mut commands = Vec::with_capacity(2);
                if edited {
                    commands.push(TranslatedCommand::new(
                        location.clone(),
                        SlackCommand::Change(SlackChangeCommand::Edit {
                            key: key.clone(),
                            message_ts: message_ts.as_str().to_owned(),
                            actor: actor.clone(),
                            text: content.text,
                            source_revision,
                            mentions: content.mentions,
                        }),
                    ));
                }
                commands.push(TranslatedCommand::new(
                    location,
                    SlackCommand::Change(SlackChangeCommand::Links {
                        key,
                        message_ts: message_ts.as_str().to_owned(),
                        actor,
                        links: content.links,
                        source_revision: links_revision,
                    }),
                ));
                Ok(commands)
            }
            Some("message_deleted") => {
                let previous = event.previous_message.as_deref();
                let channel = event
                    .channel
                    .as_deref()
                    .or_else(|| previous.and_then(|message| message.channel.as_deref()))
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_deleted has no channel")))?;
                let actor = previous
                    .and_then(|message| Self::actor(message.user.as_deref(), message.bot_id.as_deref()))
                    .or_else(|| Self::actor(event.user.as_deref(), event.bot_id.as_deref()))
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_deleted has no author")))?;
                let message_ts = event
                    .deleted_ts
                    .as_deref()
                    .or_else(|| previous.and_then(|message| message.ts.as_deref()))
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message_deleted has no deleted_ts")))?;
                let message_ts = Self::timestamp(message_ts, "deleted")?;
                Ok(vec![TranslatedCommand::new(
                    Self::location(&team_id, channel)?,
                    SlackCommand::Change(SlackChangeCommand::Delete {
                        key,
                        message_ts: message_ts.as_str().to_owned(),
                        actor,
                    }),
                )])
            }
            // A file share and a `/me` action read as ordinary posts.
            Some("bot_message" | "thread_broadcast" | "file_share" | "me_message") | None => {
                let content = SlackContent::of(&key, &team_id, event);
                if content.text.is_empty() && content.files.is_empty() {
                    return Ok(Vec::new());
                }
                let channel = event
                    .channel
                    .as_deref()
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message has no channel")))?;
                let actor = Self::actor(event.user.as_deref(), event.bot_id.as_deref())
                    .ok_or_else(|| GatewayFailure::poison(anyhow!("message has no author")))?;
                let message_ts = Self::timestamp(
                    event
                        .ts
                        .as_deref()
                        .ok_or_else(|| GatewayFailure::poison(anyhow!("message has no ts")))?,
                    "message",
                )?;
                let source_revision = event
                    .edited
                    .as_ref()
                    .map(|edited| Self::timestamp(&edited.ts, "edited"))
                    .transpose()?
                    .unwrap_or_else(|| message_ts.clone());
                Ok(vec![TranslatedCommand::new(
                    Self::location(&team_id, channel)?,
                    SlackCommand::Post(SlackPostCommand {
                        key,
                        message_ts: message_ts.as_str().to_owned(),
                        thread_ts: event.thread_ts.clone(),
                        actor,
                        text: content.text,
                        source_revision: source_revision.as_str().to_owned(),
                        mentions: content.mentions,
                        links: content.links,
                        files: content.files,
                    }),
                )])
            }
            // Slack's own notices about a conversation, not messages anyone wrote:
            // reply bookkeeping, membership, channel settings, and placeholders.
            Some(
                "message_replied" | "channel_join" | "channel_leave" | "channel_topic" | "channel_purpose"
                | "channel_name" | "channel_archive" | "channel_unarchive" | "group_join" | "group_leave"
                | "group_topic" | "group_purpose" | "group_name" | "group_archive" | "group_unarchive"
                | "ekm_access_denied" | "tombstone",
            ) => Ok(Vec::new()),
            // Any other subtype is a Slack-generated notice (pins, bot installs,
            // conversion to private, Slackbot replies) that Board does not mirror.
            Some(_) => Ok(Vec::new()),
        }
    }

    fn translate_reaction(
        &self,
        delivery: &GatewayDelivery,
        envelope: &SlackEnvelope,
        event: &SlackReactionEvent,
        remove: bool,
    ) -> Result<Vec<TranslatedCommand<SlackCommand>>, GatewayFailure> {
        if event.item.kind != "message" {
            return Ok(Vec::new());
        }
        let (team_id, team) = self.team(delivery, envelope)?;
        if team.is_bot_echo(Some(&event.user), None) {
            return Ok(Vec::new());
        }
        if event.user.is_empty() {
            return Err(GatewayFailure::poison(anyhow!("reaction has no user")));
        }
        let emoji = Emoji::try_from(event.reaction.clone()).map_err(|error| GatewayFailure::poison(anyhow!(error)))?;
        let message_ts = Self::timestamp(&event.item.ts, "reaction")?;
        Ok(vec![TranslatedCommand::new(
            Self::location(&team_id, &event.item.channel)?,
            SlackCommand::Change(SlackChangeCommand::React {
                key: team.connector_key().to_owned(),
                message_ts: message_ts.as_str().to_owned(),
                actor: SlackActor {
                    id: event.user.clone(),
                    is_bot: false,
                },
                emoji: emoji.as_str().to_owned(),
                remove,
            }),
        )])
    }
}

#[async_trait::async_trait]
impl GatewayTranslator for SlackTranslator {
    type Command = SlackCommand;

    async fn translate(
        &self,
        delivery: &GatewayDelivery,
    ) -> Result<Vec<TranslatedCommand<Self::Command>>, GatewayFailure> {
        let event_type = delivery
            .headers
            .get("X-Slack-Event-Type")
            .map(|value| value.as_str())
            .or_else(|| delivery.subject.rsplit('.').next())
            .unwrap_or_default();
        if !matches!(event_type, "message" | "reaction_added" | "reaction_removed") {
            return Ok(Vec::new());
        }
        let envelope: SlackEnvelope =
            serde_json::from_slice(&delivery.payload).map_err(|error| GatewayFailure::poison(anyhow!(error)))?;
        let Some(event) = envelope.event.as_ref() else {
            return Ok(Vec::new());
        };
        match (event_type, event) {
            ("message", SlackEvent::Message(event)) => self.translate_message(delivery, &envelope, event),
            ("reaction_added", SlackEvent::ReactionAdded(event)) => {
                self.translate_reaction(delivery, &envelope, event, false)
            }
            ("reaction_removed", SlackEvent::ReactionRemoved(event)) => {
                self.translate_reaction(delivery, &envelope, event, true)
            }
            _ => Ok(Vec::new()),
        }
    }
}
