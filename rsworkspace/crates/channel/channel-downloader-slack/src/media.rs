#[cfg(test)]
mod tests;

use channel_downloader::{MediaFile, MediaMessage, ParseMedia};
use channel_slack::{SlackEvent, files_of};
use tracing::warn;
use trogon_channel::PlatformUserId;

/// [`ParseMedia`] for raw Slack events. Reads only what the bridge carries, an
/// event that speaks to the bot, so a file posted in a linked channel is not
/// fetched unless the bot was mentioned; and files it by the bridge's own
/// chat, the user for a direct message and the channel for a mention.
pub struct SlackMedia {
    /// The bot's own user id, as `auth.test` reports it.
    pub bot: PlatformUserId,
}

impl ParseMedia for SlackMedia {
    /// Reading a Slack event needs no lookup, so it cannot fail for a while.
    type Error = std::convert::Infallible;

    async fn media(&self, body: &[u8]) -> Result<Option<MediaMessage>, Self::Error> {
        let event = match SlackEvent::from_callback(body) {
            Ok(Some(event)) => event,
            Ok(None) => return Ok(None),
            Err(e) => {
                warn!(error = %e, body_len = body.len(), "Unparseable Slack event; dropping");
                return Ok(None);
            }
        };
        let Some(addressed) = event.addressed(&self.bot) else {
            return Ok(None);
        };
        let files: Vec<_> = files_of(&event)
            .into_iter()
            .map(|file| MediaFile {
                attachment: file.attachment,
                source: file.url,
            })
            .collect();
        if files.is_empty() {
            return Ok(None);
        }
        let Some(chat) = addressed.peer() else {
            return Ok(None);
        };
        Ok(Some(MediaMessage {
            chat,
            sender: Some(addressed.user),
            files,
        }))
    }
}
