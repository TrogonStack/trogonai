#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;
use tracing::warn;

use trogon_channel::{
    ChannelAccount, CommandTriggers, InboundEvent, MessageRef, PlatformUserId, SafeToken, Sender, ThreadRef,
};

use crate::constants::{THREAD_LOOKUP_COOLDOWN, THREAD_LOOKUP_TIMEOUT};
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
///
/// Applies [`carried_text`] itself as well, so it stands on its own.
pub fn inbound(
    message: &Message,
    bot: Id<UserMarker>,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
    thread_parent: Option<Id<ChannelMarker>>,
) -> Option<DiscordInbound> {
    let text = carried_text(message, bot)?;
    let in_guild = message.guild_id.is_some();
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
            album: None,
            message_ref: MessageRef::new(message.id.get().to_string()).ok()?,
            occurred_at: message.timestamp.as_secs(),
        },
        reply_to: message.channel_id,
    })
}

/// What a message says to the bot, if the bridge carries it at all: never one
/// from a bot, in a guild only one that mentions this bot, and only one with
/// words left once the mention is removed. Checked before anything is looked
/// up, so the channels of messages that will be dropped anyway cost nothing.
fn carried_text(message: &Message, bot: Id<UserMarker>) -> Option<String> {
    let addressed = message.guild_id.is_none() || message.mentions.iter().any(|mention| mention.id == bot);
    if message.author.bot || !addressed {
        return None;
    }
    Some(strip_mentions_of(&message.content, bot)).filter(|text| !text.is_empty())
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

/// Why a carried guild message could not be placed yet: whether its channel
/// is a thread is unknown. Left for redelivery, never guessed: read as a plain
/// channel, a thread's message would land in a conversation, and an access
/// check, that are not its own.
#[derive(Debug, thiserror::Error)]
pub enum PlaceError<E: std::error::Error + 'static> {
    #[error("could not look up whether the channel is a thread")]
    Lookup(#[source] E),
    #[error("looking up whether the channel is a thread took longer than {0:?}")]
    TimedOut(Duration),
    #[error("a recent lookup failed; not asking Discord again for a while")]
    CoolingDown,
}

/// The bridge's [`DecodeInbound`]: a raw `MESSAGE_CREATE` in, the event and the
/// channel to answer in out.
pub struct DiscordDecoder<'a, T> {
    bot: Id<UserMarker>,
    account: &'a ChannelAccount,
    triggers: &'a CommandTriggers,
    /// Tells a thread from a channel.
    channels: T,
    /// Each guild channel's parent once looked up (`None` for one that is not
    /// a thread). Never evicted: a thread never changes parent nor a channel
    /// its kind, and it holds one small entry per channel the bot was spoken
    /// to in.
    parents: RefCell<HashMap<Id<ChannelMarker>, Option<Id<ChannelMarker>>>>,
    /// Until when no lookup is attempted after one failed, so while Discord is
    /// unreachable a message fails fast instead of holding up admission for
    /// every chat behind it.
    cooling_until: Cell<Option<Instant>>,
}

impl<'a, T: ThreadParent> DiscordDecoder<'a, T> {
    pub fn new(bot: Id<UserMarker>, account: &'a ChannelAccount, triggers: &'a CommandTriggers, channels: T) -> Self {
        Self {
            bot,
            account,
            triggers,
            channels,
            parents: RefCell::default(),
            cooling_until: Cell::new(None),
        }
    }

    /// The parent of `channel` if it was looked up already: `Some(None)` for a
    /// channel known not to be a thread.
    fn known_parent(&self, channel: Id<ChannelMarker>) -> Option<Option<Id<ChannelMarker>>> {
        self.parents.borrow().get(&channel).copied()
    }

    /// The channel `message` is in a thread of, if it is.
    async fn thread_parent(&self, message: &Message) -> Result<Option<Id<ChannelMarker>>, PlaceError<T::Error>> {
        if message.guild_id.is_none() {
            return Ok(None);
        }
        let channel = message.channel_id;
        if let Some(known) = self.known_parent(channel) {
            return Ok(known);
        }
        if self.cooling_until.get().is_some_and(|until| Instant::now() < until) {
            return Err(PlaceError::CoolingDown);
        }
        let looked_up = tokio::time::timeout(THREAD_LOOKUP_TIMEOUT, self.channels.thread_parent(channel)).await;
        let failure = match looked_up {
            Ok(Ok(parent)) => {
                self.parents.borrow_mut().insert(channel, parent);
                return Ok(parent);
            }
            Ok(Err(e)) => PlaceError::Lookup(e),
            Err(_) => PlaceError::TimedOut(THREAD_LOOKUP_TIMEOUT),
        };
        // Messages are admitted concurrently, so another lookup of this channel
        // may have been answered while this one was failing. The answer does
        // not change, so it is this message's too, and Discord is reachable.
        if let Some(known) = self.known_parent(channel) {
            return Ok(known);
        }
        self.cooling_until.set(Some(Instant::now() + THREAD_LOOKUP_COOLDOWN));
        Err(failure)
    }
}

impl<T: ThreadParent> DecodeInbound for DiscordDecoder<'_, T> {
    type ReplyTo = Id<ChannelMarker>;
    type Error = PlaceError<T::Error>;

    async fn decode(&self, body: &[u8]) -> Result<Option<(InboundEvent, Id<ChannelMarker>)>, Self::Error> {
        let message = match serde_json::from_slice::<Message>(body) {
            Ok(message) => message,
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Discord message; dropping");
                return Ok(None);
            }
        };
        if carried_text(&message, self.bot).is_none() {
            return Ok(None);
        }
        let parent = self.thread_parent(&message).await?;
        Ok(inbound(&message, self.bot, self.account, self.triggers, parent)
            .map(|DiscordInbound { event, reply_to }| (event, reply_to)))
    }
}
