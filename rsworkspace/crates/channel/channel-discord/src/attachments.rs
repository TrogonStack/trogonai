#[cfg(test)]
mod tests;

use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};
use twilight_model::channel::Message;
use twilight_model::channel::message::MessageFlags;

/// One file in a message: what the bridge announces, and where Discord serves
/// it.
#[derive(Clone)]
pub struct DiscordAttachment {
    /// Named by the attachment's id: short, permanent, and the same in the
    /// bridge's announcement and the downloader's record.
    pub attachment: Attachment,
    /// The CDN URL that serves the file. Discord signs it and lets it expire,
    /// so it is fetched as the message arrives and never kept.
    pub url: String,
}

/// The URL is left out: it is signed, and opens the file for whoever holds it.
impl std::fmt::Debug for DiscordAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscordAttachment")
            .field("attachment", &self.attachment)
            .finish_non_exhaustive()
    }
}

/// Every file in `message`, in the order Discord lists them.
pub fn attachments_of(message: &Message) -> Vec<DiscordAttachment> {
    let voice = message
        .flags
        .is_some_and(|flags| flags.contains(MessageFlags::IS_VOICE_MESSAGE));
    message
        .attachments
        .iter()
        .map(|attachment| {
            let mime = MimeType::or_untyped(attachment.content_type.as_deref());
            // A voice message is Discord's recorded speech, flagged on the
            // message, not on its audio file.
            let kind = AttachmentKind::of(&mime, voice);
            DiscordAttachment {
                attachment: Attachment {
                    kind,
                    mime,
                    size: Some(attachment.size),
                    platform_ref: PlatformRef::from(attachment.id.get()),
                },
                url: attachment.url.clone(),
            }
        })
        .collect()
}
