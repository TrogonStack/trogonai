#[cfg(test)]
mod tests;

use std::sync::Arc;

use twilight_http::Client;
use twilight_http::response::DeserializeBodyError;
use twilight_model::channel::ChannelType;
use twilight_model::id::Id;
use twilight_model::id::marker::ChannelMarker;

/// Which channel a thread belongs to. A message in a Discord thread names only
/// the thread, as its channel, and only the channel itself says it is a thread
/// and of what: one lookup, the one operation this trait is.
#[allow(async_fn_in_trait)]
pub trait ThreadParent {
    type Error: std::error::Error + 'static;

    /// The channel `channel` is a thread of, or `None` for a channel that is
    /// not a thread.
    async fn thread_parent(&self, channel: Id<ChannelMarker>) -> Result<Option<Id<ChannelMarker>>, Self::Error>;
}

/// Why a channel could not be looked up.
#[derive(Debug, thiserror::Error)]
pub enum ChannelLookupError {
    #[error(transparent)]
    Http(#[from] twilight_http::Error),
    #[error("Discord answered the channel lookup with a body that could not be read")]
    Body(#[from] DeserializeBodyError),
}

/// [`ThreadParent`] over the Discord HTTP API.
pub struct DiscordChannels {
    http: Arc<Client>,
}

impl DiscordChannels {
    pub fn new(http: Arc<Client>) -> Self {
        Self { http }
    }
}

impl ThreadParent for DiscordChannels {
    type Error = ChannelLookupError;

    async fn thread_parent(&self, channel: Id<ChannelMarker>) -> Result<Option<Id<ChannelMarker>>, Self::Error> {
        let channel = self.http.channel(channel).await?.model().await?;
        Ok(is_thread(channel.kind).then_some(channel.parent_id).flatten())
    }
}

fn is_thread(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::AnnouncementThread
    )
}
