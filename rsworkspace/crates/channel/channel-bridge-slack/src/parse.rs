#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use channel_slack::{SlackChannelId, SlackEvent, SlackTs, files_of};
use serde::Deserialize;
use tracing::warn;
use trogon_channel::{ChannelAccount, CommandTriggers, Endpoint, InboundEvent, MessageRef, PlatformUserId, Sender};
use trogon_std::EpochClock;

/// Where a reply goes: the conversation, and the thread within it when there
/// is one. `Copy` because the pipeline hands it to every send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlackTarget {
    pub channel: SlackChannelId,
    pub thread: Option<SlackTs>,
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
/// - anything that does not speak to the bot ([`SlackEvent::addressed`]): only
///   a direct message or a mention of the bot in a channel, never an edit or
///   a deletion, never anything a bot posted;
/// - messages with no words left once the mention is removed and no file.
///
/// In a direct message the conversation is keyed on the user, not on the DM
/// channel: Slack gives a DM its own id, and a seeded principal is linked by
/// user. In a channel it is keyed on the channel, and the reply goes in the
/// thread of the message that asked, so a channel is not filled with answers.
fn inbound(
    event: SlackEvent,
    bot: &PlatformUserId,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
) -> Option<SlackInbound> {
    let addressed = event.addressed(bot)?;
    let text = Some(unescape(&strip_mentions_of(
        event.text.as_deref().unwrap_or_default(),
        bot,
    )))
    .filter(|text| !text.is_empty());
    let attachments: Vec<_> = files_of(&event).into_iter().map(|file| file.attachment).collect();
    // Words or a file, as sent, the same as Telegram and Discord: a file with
    // no message is still something said to the bot.
    if text.is_none() && attachments.is_empty() {
        return None;
    }
    let (body, command) = text
        .map(|text| triggers.parse(&text, account.account()))
        .map_or((None, None), |parsed| (parsed.body, parsed.command));
    let ts = SlackTs::new(event.ts.as_deref()?).ok()?;
    let thread = event.thread_ts.as_deref().and_then(|raw| SlackTs::new(raw).ok());

    // A channel mention is answered in a thread, rooted at the message that
    // asked when it was not in one yet, and that thread is the conversation;
    // a direct message is one conversation unless the user opened a thread.
    let root = if addressed.in_channel {
        Some(thread.unwrap_or(ts))
    } else {
        thread
    };
    Some(SlackInbound {
        event: InboundEvent {
            endpoint: account.endpoint_for(&addressed.peer()?),
            thread: root.map(SlackTs::thread_ref),
            sender: sender(addressed.user),
            text: body,
            command,
            // Fetched out of band by channel-downloader-slack (ADR#0044),
            // under the same handles.
            attachments,
            album: None,
            message_ref: MessageRef::new(ts.to_string()).ok()?,
            occurred_at: i64::try_from(ts.seconds()).ok()?,
        },
        reply_to: SlackTarget {
            channel: addressed.channel,
            thread: root,
        },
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

/// Where a conversation lives (see [`channel_slack::peer`]).
fn endpoint(
    account: &ChannelAccount,
    user: &PlatformUserId,
    channel: SlackChannelId,
    direct: bool,
) -> Option<Endpoint> {
    Some(account.endpoint_for(&channel_slack::peer(user, channel, direct)?))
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
            match SlackEvent::from_callback(body) {
                Ok(Some(event)) => inbound(event, &self.bot, self.account, self.triggers),
                Ok(None) => None,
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
