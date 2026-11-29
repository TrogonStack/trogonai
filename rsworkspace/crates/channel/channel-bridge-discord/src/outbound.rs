use crate::constants::EDIT_INTERVAL;
use crate::constants::TEXT_CHUNK_LIMIT;
use channel_acp_port::{EditText, SendText, SendTyping, chunk_utf16};
use std::time::Duration;
use twilight_http::Client;
use twilight_http::request::channel::message::{CreateMessage, UpdateMessage};
use twilight_http::response::{DeserializeBodyError, Response};
use twilight_model::channel::Message;
use twilight_model::channel::message::AllowedMentions;
use twilight_model::id::Id;
use twilight_model::id::marker::ChannelMarker;

#[cfg(test)]
mod tests;

/// Agent text is untrusted in a guild: a hallucinated or prompt-injected
/// `@everyone`, role or user mention would otherwise notify its targets. The
/// mentions still render; they just ping nobody.
static NO_PINGS: AllowedMentions = AllowedMentions {
    parse: Vec::new(),
    replied_user: false,
    roles: Vec::new(),
    users: Vec::new(),
};

pub struct DiscordOutbound {
    http: std::sync::Arc<Client>,
}

impl DiscordOutbound {
    pub fn new(http: std::sync::Arc<Client>) -> Self {
        Self { http }
    }
}

impl SendTyping<Id<ChannelMarker>> for DiscordOutbound {
    type Error = twilight_http::Error;
    type Output = Response<twilight_http::response::marker::EmptyBody>;

    async fn typing(&self, channel: Id<ChannelMarker>) -> Result<Self::Output, Self::Error> {
        self.http.create_typing_trigger(channel).await
    }
}

/// Why a message could not be sent or edited. Sending reads the created
/// message back, because its id is what a later edit names.
#[derive(Debug, thiserror::Error)]
pub enum DiscordSendError {
    #[error(transparent)]
    Http(#[from] twilight_http::Error),
    #[error("Discord accepted the message but its reply could not be read")]
    Body(#[from] DeserializeBodyError),
}

/// Not a pure passthrough, unlike the other outbound operations: sending reads
/// the created message back. The pipeline edits a reply as it grows, an edit
/// names the message by id, and on Discord that id exists only in the response
/// body, which a caller generic over platforms cannot read.
impl SendText<Id<ChannelMarker>> for DiscordOutbound {
    type Error = DiscordSendError;
    type Message = Message;

    async fn send_text(&self, channel: Id<ChannelMarker>, text: &str) -> Result<Self::Message, Self::Error> {
        Ok(reply(&self.http, channel, text).await?.model().await?)
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        chunk_utf16(text, TEXT_CHUNK_LIMIT)
    }
}

impl EditText<Id<ChannelMarker>> for DiscordOutbound {
    type Edited = Response<Message>;

    async fn edit_text(
        &self,
        _channel: Id<ChannelMarker>,
        sent: &Self::Message,
        text: &str,
    ) -> Result<Self::Edited, Self::Error> {
        Ok(edit(&self.http, sent, text).await?)
    }

    fn edit_interval(&self) -> Duration {
        EDIT_INTERVAL
    }
}

/// An edit keeps the same guard as the message it replaces: new text in an old
/// message pings nobody either.
fn edit<'a>(http: &'a Client, sent: &Message, text: &'a str) -> UpdateMessage<'a> {
    http.update_message(sent.channel_id, sent.id)
        .content(Some(text))
        .allowed_mentions(Some(&NO_PINGS))
}

fn reply<'a>(http: &'a Client, channel: Id<ChannelMarker>, text: &'a str) -> CreateMessage<'a> {
    http.create_message(channel)
        .content(text)
        .allowed_mentions(Some(&NO_PINGS))
}
