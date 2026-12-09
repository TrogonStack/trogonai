#[cfg(test)]
mod tests;

use channel_discord::{Place, PlaceError, ThreadParent, ThreadPlacement, addressed, attachments_of, place};
use channel_downloader::{MediaFile, MediaMessage, ParseMedia};
use tracing::warn;
use trogon_channel::PlatformUserId;
use twilight_model::channel::Message;
use twilight_model::id::Id;
use twilight_model::id::marker::UserMarker;

/// [`ParseMedia`] for raw `MESSAGE_CREATE` events. Reads only what the bridge
/// carries, a message that speaks to the bot, so a file posted in a linked
/// guild channel is not fetched unless the bot was spoken to; and files it by
/// the bridge's own chat, a thread under its parent channel.
pub struct DiscordMedia<T> {
    pub bot: Id<UserMarker>,
    pub placement: ThreadPlacement<T>,
}

impl<T: ThreadParent> ParseMedia for DiscordMedia<T> {
    /// Whether a guild channel is a thread could not be learned this time.
    type Error = PlaceError<T::Error>;

    async fn media(&self, body: &[u8]) -> Result<Option<MediaMessage>, Self::Error> {
        let message = match serde_json::from_slice::<Message>(body) {
            Ok(message) => message,
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Discord message; dropping");
                return Ok(None);
            }
        };
        if !addressed(&message, self.bot) {
            return Ok(None);
        }
        let files: Vec<_> = attachments_of(&message)
            .into_iter()
            .map(|file| MediaFile {
                attachment: file.attachment,
                source: file.url,
            })
            .collect();
        // Placing a guild message may cost a lookup: none for a message with
        // nothing to fetch.
        if files.is_empty() {
            return Ok(None);
        }
        let Place { peer, .. } = place(&message, self.placement.thread_parent(&message).await?);
        Ok(Some(MediaMessage {
            chat: peer,
            sender: Some(PlatformUserId::from(message.author.id.get())),
            files,
        }))
    }
}
