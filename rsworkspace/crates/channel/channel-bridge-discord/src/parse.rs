#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use std::cell::RefCell;
use std::collections::HashMap;
use tracing::warn;

use trogon_channel::{
    ChannelAccount, CommandTriggers, InboundEvent, MessageRef, PlatformUserId, SafeToken, Sender, ThreadRef,
};

use crate::thread_parent::ThreadParent;
use twilight_model::channel::Message;
use twilight_model::id::Id;
use twilight_model::id::marker::{ChannelMarker, UserMarker};

/// A message the bridge carries, and where its reply goes.
///
/// The two differ for a direct message. Discord gives a DM its own channel id,
/// unrelated to the user's id, so keying the conversation on the channel would
/// mean no seeded user could ever be recognized in their own DMs. The
/// conversation is keyed on the user instead, the same endpoint a seeded
/// principal is linked to (and the same shape Telegram has, where a private
/// chat's id is the user's id), and the reply still goes to the DM channel.
#[derive(Debug)]
pub struct DiscordInbound {
    pub event: InboundEvent,
    pub reply_to: Id<ChannelMarker>,
}

/// Normalize a raw `MESSAGE_CREATE` into the channel-neutral event, or `None`
/// for what the bridge does not carry:
///
/// - messages from bots, this one included, so the bridge never answers itself
///   or another bot into a loop;
/// - guild messages that do not mention this bot, so a bot added to a server
///   speaks when spoken to rather than replying to every line in every channel;
/// - messages with no words left once the mention is removed.
///
/// Whatever is dropped here stays on the raw stream with full fidelity.
///
/// `thread_parent` is the channel the message's channel is a thread of, when
/// it is one. A thread is keyed as its parent channel plus the thread, so it
/// has the channel's access and a conversation of its own, and its reply goes
/// in the thread.
pub fn inbound(
    message: &Message,
    bot: Id<UserMarker>,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
    thread_parent: Option<Id<ChannelMarker>>,
) -> Option<DiscordInbound> {
    if !carried(message, bot) {
        return None;
    }
    let in_guild = message.guild_id.is_some();

    let text = strip_mentions_of(&message.content, bot);
    if text.is_empty() {
        return None;
    }
    let parsed = triggers.parse(&text, account.account());

    let (peer, thread) = match (in_guild, thread_parent) {
        (true, Some(parent)) => (
            SafeToken::from(parent.get()),
            Some(ThreadRef::from(message.channel_id.get())),
        ),
        (true, None) => (SafeToken::from(message.channel_id.get()), None),
        (false, _) => (SafeToken::from(message.author.id.get()), None),
    };

    Some(DiscordInbound {
        event: InboundEvent {
            thread,
            endpoint: account.endpoint_for(&peer),
            sender: Sender {
                platform_user_id: PlatformUserId::from(message.author.id.get()),
                display_name: message
                    .author
                    .global_name
                    .clone()
                    .unwrap_or_else(|| message.author.name.clone()),
            },
            text: parsed.body,
            command: parsed.command,
            // Empty until a downloader exists to redeem attachments out of band
            // (ADR#0044), exactly as for Telegram.
            attachments: Vec::new(),
            message_ref: MessageRef::new(message.id.get().to_string()).ok()?,
            occurred_at: message.timestamp.as_secs(),
        },
        reply_to: message.channel_id,
    })
}

/// Whether the bridge carries a message at all: never one from a bot, and in a
/// guild only one that mentions this bot. Checked before anything is looked
/// up, so the channels of messages that will be dropped anyway cost nothing.
fn carried(message: &Message, bot: Id<UserMarker>) -> bool {
    !message.author.bot && (message.guild_id.is_none() || message.mentions.iter().any(|mention| mention.id == bot))
}

/// Remove `<@id>` and `<@!id>` mentions of the bot: they address the message,
/// they are not part of what the user is saying.
fn strip_mentions_of(content: &str, bot: Id<UserMarker>) -> String {
    let id = bot.get();
    content
        .replace(&format!("<@{id}>"), "")
        .replace(&format!("<@!{id}>"), "")
        .trim()
        .to_string()
}

/// The bridge's [`DecodeInbound`]: a raw `MESSAGE_CREATE` in, the event and the
/// channel to answer in out.
pub struct DiscordDecoder<'a, T> {
    pub bot: Id<UserMarker>,
    pub account: &'a ChannelAccount,
    pub triggers: &'a CommandTriggers,
    /// Tells a thread from a channel, looked up once per channel.
    pub channels: T,
    /// Each guild channel's parent once looked up (`None` for one that is not a
    /// thread), so a busy thread is not looked up for every message.
    pub parents: RefCell<HashMap<Id<ChannelMarker>, Option<Id<ChannelMarker>>>>,
}

impl<T: ThreadParent> DiscordDecoder<'_, T> {
    /// The channel `message` is in a thread of, if it is. A failed lookup is
    /// logged and answered as "not a thread", which is how every message was
    /// read before threads were, and is not cached, so the next message asks
    /// again.
    async fn thread_parent(&self, message: &Message) -> Option<Id<ChannelMarker>> {
        message.guild_id?;
        let channel = message.channel_id;
        if let Some(known) = self.parents.borrow().get(&channel) {
            return *known;
        }
        match self.channels.thread_parent(channel).await {
            Ok(parent) => {
                self.parents.borrow_mut().insert(channel, parent);
                parent
            }
            Err(e) => {
                warn!(error = %e, channel = %channel, "Could not tell whether a channel is a thread; reading it as a channel");
                None
            }
        }
    }
}

impl<T: ThreadParent> DecodeInbound for DiscordDecoder<'_, T> {
    type ReplyTo = Id<ChannelMarker>;

    async fn decode(&self, body: &[u8]) -> Option<(InboundEvent, Id<ChannelMarker>)> {
        let message = match serde_json::from_slice::<Message>(body) {
            Ok(message) => message,
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Discord message; dropping");
                return None;
            }
        };
        if !carried(&message, self.bot) {
            return None;
        }
        let parent = self.thread_parent(&message).await;
        let DiscordInbound { event, reply_to } = inbound(&message, self.bot, self.account, self.triggers, parent)?;
        Some((event, reply_to))
    }
}
