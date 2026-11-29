#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use serde::Deserialize;
use tracing::warn;
use trogon_channel::{ChannelAccount, CommandTriggers, InboundEvent, MessageRef, PlatformUserId, SafeToken, Sender};

use crate::slack_channel_id::SlackChannelId;
use crate::slack_ts::SlackTs;

/// Where a reply goes: the conversation, and the thread within it when there
/// is one. `Copy` because the pipeline hands it to every send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlackTarget {
    pub channel: SlackChannelId,
    pub thread: Option<SlackTs>,
}

/// The `event_callback` envelope as the gateway stores it: the bytes Slack
/// sent, over HTTP or Socket Mode alike. Only the fields the bridge reads.
#[derive(Deserialize)]
struct EventCallbackWire {
    #[serde(rename = "type")]
    kind: String,
    event: EventWire,
}

#[derive(Deserialize)]
struct EventWire {
    #[serde(rename = "type")]
    kind: String,
    /// Set on every message that is not a plain user message: edits,
    /// deletions, joins, bot posts.
    subtype: Option<String>,
    bot_id: Option<String>,
    user: Option<String>,
    text: Option<String>,
    channel: Option<String>,
    channel_type: Option<String>,
    ts: Option<String>,
    thread_ts: Option<String>,
}

/// A message the bridge carries, and where its reply goes.
#[derive(Debug)]
pub struct SlackInbound {
    pub event: InboundEvent,
    pub reply_to: SlackTarget,
}

/// Normalize one Slack event into the channel-neutral event, or `None` for what
/// the bridge does not carry:
///
/// - anything but a direct message (`message` in an `im`) or a mention of the
///   bot in a channel (`app_mention`), so a bot added to a channel speaks when
///   spoken to. A channel message that mentions the bot arrives as both events
///   when the app subscribes to both; only the mention is answered;
/// - edits, deletions and other message subtypes, and anything a bot posted,
///   this one included, so the bridge never answers itself into a loop;
/// - messages with no words left once the mention is removed.
///
/// In a direct message the conversation is keyed on the user, not on the DM
/// channel: Slack gives a DM its own id, and a seeded principal is linked by
/// user. In a channel it is keyed on the channel, and the reply goes in the
/// thread of the message that asked, so a channel is not filled with answers.
fn inbound(
    wire: EventCallbackWire,
    bot: &PlatformUserId,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
) -> Option<SlackInbound> {
    if wire.kind != "event_callback" {
        return None;
    }
    let event = wire.event;
    if event.subtype.is_some() || event.bot_id.is_some() {
        return None;
    }
    let in_channel = match (event.kind.as_str(), event.channel_type.as_deref()) {
        ("message", Some("im")) => false,
        ("app_mention", _) => true,
        _ => return None,
    };
    let user = PlatformUserId::new(event.user?).ok()?;
    if &user == bot {
        return None;
    }

    let text = strip_mentions_of(event.text.as_deref().unwrap_or_default(), bot);
    if text.is_empty() {
        return None;
    }
    let parsed = triggers.parse(&text, account.account());
    let channel = SlackChannelId::new(&event.channel?).ok()?;
    let ts = SlackTs::new(event.ts.as_deref()?).ok()?;
    let thread = event.thread_ts.as_deref().and_then(|raw| SlackTs::new(raw).ok());

    let peer = if in_channel {
        SafeToken::new(channel.as_str()).ok()?
    } else {
        SafeToken::new(user.as_str()).ok()?
    };

    Some(SlackInbound {
        event: InboundEvent {
            endpoint: account.endpoint_for(&peer),
            // Events carry only the user's id; a name would cost an API call
            // per message, and nothing downstream needs more than an id yet.
            sender: Sender {
                display_name: user.to_string(),
                platform_user_id: user,
            },
            text: parsed.body,
            command: parsed.command,
            attachments: Vec::new(),
            message_ref: MessageRef::new(ts.to_string()).ok()?,
            occurred_at: i64::try_from(ts.seconds()).ok()?,
        },
        reply_to: SlackTarget {
            channel,
            thread: if in_channel { Some(thread.unwrap_or(ts)) } else { thread },
        },
    })
}

/// Remove `<@BOT>` mentions: they address the message, they are not part of
/// what the user is saying. Slack also writes `<@BOT|name>` in some clients.
fn strip_mentions_of(text: &str, bot: &PlatformUserId) -> String {
    let id = bot.as_str();
    let mut rest = text;
    let mut kept = String::with_capacity(text.len());
    let open = format!("<@{id}");
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let end = match after.as_bytes().first() {
            Some(b'>') => Some(1),
            Some(b'|') => after.find('>').map(|close| close + 1),
            _ => None,
        };
        match end {
            Some(end) => {
                kept.push_str(&rest[..start]);
                rest = &after[end..];
            }
            None => {
                kept.push_str(&rest[..start + open.len()]);
                rest = after;
            }
        }
    }
    kept.push_str(rest);
    kept.trim().to_string()
}

/// The bridge's [`DecodeInbound`]: a raw Slack event in, the event and where
/// to answer out.
pub struct SlackDecoder<'a> {
    /// The bot's own user id, as `auth.test` reports it.
    pub bot: PlatformUserId,
    pub account: &'a ChannelAccount,
    pub triggers: &'a CommandTriggers,
}

impl DecodeInbound for SlackDecoder<'_> {
    type ReplyTo = SlackTarget;

    fn decode(&self, body: &[u8]) -> Option<(InboundEvent, SlackTarget)> {
        let wire = match serde_json::from_slice::<EventCallbackWire>(body) {
            Ok(wire) => wire,
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Slack event; dropping");
                return None;
            }
        };
        let SlackInbound { event, reply_to } = inbound(wire, &self.bot, self.account, self.triggers)?;
        Some((event, reply_to))
    }
}
