#[cfg(test)]
mod tests;

use std::convert::Infallible;

use channel_downloader::{MediaFile, MediaMessage, ParseMedia};
use channel_telegram::media_of;
use teloxide::types::{Update, UpdateKind};
use tracing::warn;
use trogon_channel::{PlatformUserId, SafeToken};

/// [`ParseMedia`] for raw Bot API updates. A Telegram message carries at most
/// one file: an album arrives as one message per file.
pub struct TelegramMedia;

impl ParseMedia for TelegramMedia {
    type Error = Infallible;

    async fn media(&self, body: &[u8]) -> Result<Option<MediaMessage>, Self::Error> {
        let Ok(update) = serde_json::from_slice::<Update>(body) else {
            return Ok(None);
        };
        let UpdateKind::Message(message) = &update.kind else {
            return Ok(None);
        };
        let attachment = match media_of(message) {
            None => return Ok(None),
            Some(Ok(attachment)) => attachment,
            Some(Err(e)) => {
                warn!(error = %e, "A Telegram file could not be named; dropping");
                return Ok(None);
            }
        };
        Ok(Some(MediaMessage {
            chat: SafeToken::from(message.chat.id.0),
            sender: message.from.as_ref().map(|from| PlatformUserId::from(from.id.0)),
            files: vec![MediaFile {
                // A `file_id` is redeemed as it is.
                source: attachment.platform_ref.as_str().to_owned(),
                attachment,
            }],
        }))
    }
}
