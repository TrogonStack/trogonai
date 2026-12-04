#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use serde::Deserialize;
use tracing::warn;
use trogon_channel::{
    ChannelAccount, CommandTriggers, Endpoint, InboundEvent, MessageRef, PlatformUserId, SafeToken, Sender,
};
use trogon_std::EpochClock;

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

/// A slash command as the gateway stores it: form-encoded over HTTP, JSON over
/// Socket Mode, with the same fields either way.
#[derive(Deserialize)]
struct SlashCommandWire {
    command: String,
    #[serde(default)]
    text: String,
    user_id: String,
    channel_id: String,
    trigger_id: String,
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

    let text = unescape(&strip_mentions_of(event.text.as_deref().unwrap_or_default(), bot));
    if text.is_empty() {
        return None;
    }
    let parsed = triggers.parse(&text, account.account());
    let channel = SlackChannelId::new(&event.channel?).ok()?;
    let ts = SlackTs::new(event.ts.as_deref()?).ok()?;
    let thread = event.thread_ts.as_deref().and_then(|raw| SlackTs::new(raw).ok());

    // A channel mention is answered in a thread, rooted at the message that
    // asked when it was not in one yet, and that thread is the conversation;
    // a direct message is one conversation unless the user opened a thread.
    let root = if in_channel { Some(thread.unwrap_or(ts)) } else { thread };
    Some(SlackInbound {
        event: InboundEvent {
            endpoint: endpoint(account, &user, channel, !in_channel)?,
            thread: root.map(SlackTs::thread_ref),
            sender: sender(user),
            text: parsed.body,
            command: parsed.command,
            attachments: Vec::new(),
            album: None,
            message_ref: MessageRef::new(ts.to_string()).ok()?,
            occurred_at: i64::try_from(ts.seconds()).ok()?,
        },
        reply_to: SlackTarget { channel, thread: root },
    })
}

/// Normalize a slash command addressed to this app. A command that is one of
/// the configured triggers (`/new`) is that command, with whatever followed it
/// as the message; any other is the text after it, sent to the agent. A
/// slash command is the one way to send `/new` in a direct message, since the
/// Slack client keeps a message that starts with `/` for itself.
///
/// Keyed like a message: on the user in a direct message (a `D…` channel), on
/// the channel otherwise. Slash commands work in every DM, including one between
/// two people the bot is not in, so a command from any DM is the invoker's own
/// conversation with the bot and is answered there, by posting to their user
/// id, which Slack delivers to their DM with the app. Elsewhere the answer goes
/// to the channel, not a thread, since a slash command is not part of one. A
/// command carries no timestamp, so its `trigger_id`, unique per invocation, is
/// its reference.
fn slash_command(
    wire: SlashCommandWire,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
    occurred_at: i64,
) -> Option<SlackInbound> {
    let user = PlatformUserId::new(wire.user_id).ok()?;
    let channel = SlackChannelId::new(&wire.channel_id).ok()?;
    // Joined, because a trigger is recognized only as the first token of a
    // message; a command that is not one sends just the words after it.
    let invoked = format!("{} {}", wire.command, wire.text);
    let parsed = triggers.parse(invoked.trim(), account.account());
    let (command, text) = match parsed.command {
        Some(command) => (Some(command), parsed.body),
        None => (None, Some(wire.text.trim().to_string()).filter(|text| !text.is_empty())),
    };
    if command.is_none() && text.is_none() {
        return None;
    }

    let direct = channel.is_direct_message();
    let reply_channel = if direct {
        SlackChannelId::new(user.as_str()).ok()?
    } else {
        channel
    };

    Some(SlackInbound {
        event: InboundEvent {
            endpoint: endpoint(account, &user, channel, direct)?,
            // A slash command is not part of a thread: it addresses the chat.
            thread: None,
            sender: sender(user),
            text,
            command,
            attachments: Vec::new(),
            album: None,
            message_ref: MessageRef::new(wire.trigger_id).ok()?,
            occurred_at,
        },
        reply_to: SlackTarget {
            channel: reply_channel,
            thread: None,
        },
    })
}

/// Where a conversation lives: with the user in a direct message, since Slack
/// gives a DM its own id and a seeded principal is linked by user; with the
/// channel anywhere else.
fn endpoint(
    account: &ChannelAccount,
    user: &PlatformUserId,
    channel: SlackChannelId,
    direct: bool,
) -> Option<Endpoint> {
    if direct {
        Some(account.endpoint_for(user.token()))
    } else {
        Some(account.endpoint_for(&SafeToken::new(channel.as_str()).ok()?))
    }
}

/// Events and commands carry only the user's id; a name would cost an API
/// call per message, and nothing downstream needs more than an id yet.
fn sender(user: PlatformUserId) -> Sender {
    Sender {
        display_name: user.to_string(),
        platform_user_id: user,
    }
}

/// Remove `<@BOT>` mentions: they address the message, they are not part of
/// what the user is saying. Slack also writes `<@BOT|name>` in some clients.
fn strip_mentions_of(text: &str, bot: &PlatformUserId) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("<@") {
        kept.push_str(before);
        match after.split_once('>') {
            Some((inner, tail)) if inner.split('|').next() == Some(bot.as_str()) => rest = tail,
            _ => {
                kept.push_str("<@");
                rest = after;
            }
        }
    }
    kept.push_str(rest);
    kept.trim().to_string()
}

/// Slack sends the `&`, `<` and `>` a user typed as `&amp;`, `&lt;` and `&gt;`,
/// keeping the bare characters for its own markup. Run after the mentions are
/// gone, so the agent reads what the user wrote and a typed `<@BOT>` stays text.
fn unescape(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        kept.push_str(before);
        let entities = [("amp;", '&'), ("lt;", '<'), ("gt;", '>')];
        match entities.iter().find(|(name, _)| after.starts_with(name)) {
            Some((name, c)) => {
                kept.push(*c);
                rest = &after[name.len()..];
            }
            None => {
                kept.push('&');
                rest = after;
            }
        }
    }
    kept.push_str(rest);
    kept
}

/// The bridge's [`DecodeInbound`]: a raw Slack event in, the event and where
/// to answer out.
pub struct SlackDecoder<'a, C> {
    /// The bot's own user id, as `auth.test` reports it.
    pub bot: PlatformUserId,
    pub account: &'a ChannelAccount,
    pub triggers: &'a CommandTriggers,
    /// When a slash command, which carries no timestamp of its own, occurred.
    pub clock: C,
}

impl<C: EpochClock> SlackDecoder<'_, C> {
    fn now(&self) -> i64 {
        self.clock
            .system_time()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
    }
}

impl<C: EpochClock> DecodeInbound for SlackDecoder<'_, C> {
    type ReplyTo = SlackTarget;
    type Error = std::convert::Infallible;

    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, SlackTarget)>, Self::Error> {
        Ok(self.place(body))
    }
}

impl<C: EpochClock> SlackDecoder<'_, C> {
    /// Slack needs no lookup, so placing a message is all of decoding it.
    pub(crate) fn place(&self, body: &[u8]) -> Option<(InboundEvent, SlackTarget)> {
        // Over HTTP a slash command is form-encoded; everything else, and a
        // command over Socket Mode, is JSON. An event is the common case, so it
        // is tried first.
        let decoded = if body.trim_ascii_start().starts_with(b"{") {
            match serde_json::from_slice::<EventCallbackWire>(body) {
                Ok(wire) => inbound(wire, &self.bot, self.account, self.triggers),
                Err(event_error) => match serde_json::from_slice::<SlashCommandWire>(body) {
                    Ok(command) => slash_command(command, self.account, self.triggers, self.now()),
                    Err(command_error) => {
                        warn!(%event_error, %command_error, body_len = body.len(), "Unparseable Slack payload; dropping");
                        return None;
                    }
                },
            }
        } else {
            match serde_urlencoded::from_bytes::<SlashCommandWire>(body) {
                Ok(command) => slash_command(command, self.account, self.triggers, self.now()),
                Err(e) => {
                    warn!(error = %e, body_len = body.len(), "Unparseable Slack slash command; dropping");
                    return None;
                }
            }
        };
        let SlackInbound { event, reply_to } = decoded?;
        Some((event, reply_to))
    }
}
