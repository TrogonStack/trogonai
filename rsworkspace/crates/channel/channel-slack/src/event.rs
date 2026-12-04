#[cfg(test)]
mod tests;

use serde::Deserialize;
use trogon_channel::{PlatformUserId, SafeToken};

use crate::constants::FILE_SHARE;
use crate::slack_channel_id::SlackChannelId;

/// A file object in a message event. Only the fields a Slack consumer reads.
#[derive(Deserialize)]
pub(crate) struct FileWire {
    pub(crate) id: String,
    pub(crate) mimetype: Option<String>,
    pub(crate) size: Option<u64>,
    /// `hosted` for a file in Slack; `external` for a link to one elsewhere,
    /// `tombstone` for one deleted, `hidden_by_limit` for one a free
    /// workspace no longer shows.
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) is_external: bool,
    /// `slack_audio` for an audio clip recorded in Slack.
    pub(crate) subtype: Option<String>,
    pub(crate) url_private: Option<String>,
    pub(crate) url_private_download: Option<String>,
}

/// The `event_callback` envelope as the gateway stores it: the bytes Slack
/// sent, over HTTP or Socket Mode alike.
#[derive(Deserialize)]
struct EventCallbackWire {
    #[serde(rename = "type")]
    kind: String,
    event: SlackEvent,
}

/// One Events API event. Only the fields a Slack consumer reads.
#[derive(Deserialize)]
pub struct SlackEvent {
    #[serde(rename = "type")]
    kind: String,
    /// Set on every message that is not a plain user message: edits,
    /// deletions, joins, bot posts, and files shared.
    subtype: Option<String>,
    bot_id: Option<String>,
    user: Option<String>,
    pub text: Option<String>,
    channel: Option<String>,
    channel_type: Option<String>,
    pub ts: Option<String>,
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub(crate) files: Vec<FileWire>,
}

/// Who spoke to the bot, and in which conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addressed {
    pub user: PlatformUserId,
    pub channel: SlackChannelId,
    /// A mention in a channel rather than a direct message.
    pub in_channel: bool,
}

impl SlackEvent {
    /// The event in an `event_callback` body, or `None` for any other kind of
    /// envelope. An error means `body` is not an event callback at all: on
    /// the bridge's stream it may be a slash command.
    pub fn from_callback(body: &[u8]) -> Result<Option<Self>, serde_json::Error> {
        let wire: EventCallbackWire = serde_json::from_slice(body)?;
        Ok((wire.kind == "event_callback").then_some(wire.event))
    }

    /// Whether this event speaks to `bot`, and who spoke where if it does:
    ///
    /// - a direct message (`message` in an `im`) or a mention of the bot in a
    ///   channel (`app_mention`), so a bot added to a channel speaks when
    ///   spoken to. A channel message that mentions the bot arrives as both
    ///   events when the app subscribes to both; only the mention counts;
    /// - never an edit, a deletion or another subtype but a shared file, and
    ///   never anything a bot posted, `bot` included, so nothing answers
    ///   itself into a loop.
    pub fn addressed(&self, bot: &PlatformUserId) -> Option<Addressed> {
        if self.subtype.as_deref().is_some_and(|subtype| subtype != FILE_SHARE) || self.bot_id.is_some() {
            return None;
        }
        let in_channel = match (self.kind.as_str(), self.channel_type.as_deref()) {
            ("message", Some("im")) => false,
            ("app_mention", _) => true,
            _ => return None,
        };
        let user = PlatformUserId::new(self.user.clone()?).ok()?;
        if &user == bot {
            return None;
        }
        Some(Addressed {
            user,
            channel: SlackChannelId::new(self.channel.as_deref()?).ok()?,
            in_channel,
        })
    }
}

impl Addressed {
    /// The peer this conversation's endpoint names (see [`peer`]).
    pub fn peer(&self) -> Option<SafeToken> {
        peer(&self.user, self.channel, !self.in_channel)
    }
}

/// Which chat a conversation is: the user in a direct message, since Slack
/// gives a DM an id of its own and a seeded principal is linked by user; the
/// channel anywhere else.
pub fn peer(user: &PlatformUserId, channel: SlackChannelId, direct: bool) -> Option<SafeToken> {
    if direct {
        Some(user.token().clone())
    } else {
        SafeToken::new(channel.as_str()).ok()
    }
}
