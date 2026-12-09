#[cfg(test)]
mod tests;

use channel_acp_port::DecodeInbound;
use channel_discord::{Place, PlaceError, ThreadParent, ThreadPlacement, addressed, attachments_of, place};
use tracing::warn;

use trogon_channel::{ChannelAccount, CommandTriggers, InboundEvent, MessageRef, PlatformUserId, Sender};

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
/// - messages with no words left once the mention is removed and no file.
///
/// Whatever is dropped here stays on the raw stream with full fidelity.
///
/// `thread_parent` is the channel the message's channel is a thread of, when
/// it is one. A thread is keyed as its parent channel plus the thread, so it
/// has the channel's access and a conversation of its own, and its reply goes
/// in the thread.
///
/// Applies the same gate as the decoder itself, so it stands on its own.
pub fn inbound(
    message: &Message,
    bot: Id<UserMarker>,
    account: &ChannelAccount,
    triggers: &CommandTriggers,
    thread_parent: Option<Id<ChannelMarker>>,
) -> Option<DiscordInbound> {
    if !addressed(message, bot) {
        return None;
    }
    let text = Some(strip_mentions_of(&message.content, bot)).filter(|text| !text.is_empty());
    let attachments: Vec<_> = attachments_of(message)
        .into_iter()
        .map(|file| file.attachment)
        .collect();
    // Words or a file, as sent, the same as Telegram: a file with no caption
    // is still something said to the bot.
    if text.is_none() && attachments.is_empty() {
        return None;
    }
    let (body, command) = text
        .map(|text| triggers.parse(&text, account.account()))
        .map_or((None, None), |parsed| (parsed.body, parsed.command));
    let Place { peer, thread } = place(message, thread_parent);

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
            text: body,
            command,
            // Fetched out of band by channel-downloader-discord (ADR#0044),
            // under the same handles.
            attachments,
            album: None,
            message_ref: MessageRef::new(message.id.get().to_string()).ok()?,
            occurred_at: message.timestamp.as_secs(),
        },
        reply_to: message.channel_id,
    })
}

/// Whether the bridge carries `message` at all: one that speaks to the bot,
/// with words left once the mention is removed or a file. Checked before
/// anything is looked up, so the channels of messages that will be dropped
/// anyway cost nothing.
fn carried(message: &Message, bot: Id<UserMarker>) -> bool {
    addressed(message, bot) && (!strip_mentions_of(&message.content, bot).is_empty() || !message.attachments.is_empty())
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
    bot: Id<UserMarker>,
    account: &'a ChannelAccount,
    triggers: &'a CommandTriggers,
    /// Tells a thread from a channel, remembering each answer.
    placement: ThreadPlacement<T>,
}

impl<'a, T: ThreadParent> DiscordDecoder<'a, T> {
    pub fn new(bot: Id<UserMarker>, account: &'a ChannelAccount, triggers: &'a CommandTriggers, channels: T) -> Self {
        Self {
            bot,
            account,
            triggers,
            placement: ThreadPlacement::new(channels),
        }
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
        if !carried(&message, self.bot) {
            return Ok(None);
        }
        let parent = self.placement.thread_parent(&message).await?;
        Ok(inbound(&message, self.bot, self.account, self.triggers, parent)
            .map(|DiscordInbound { event, reply_to }| (event, reply_to)))
    }
}
