#[cfg(test)]
mod tests;

use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};
use twilight_model::channel::Message;
use twilight_model::channel::message::MessageFlags;

use crate::constants::UNTYPED;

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
        .filter_map(|attachment| {
            // A media type Discord gives none, or one that is not one, is
            // untyped; `UNTYPED` always is one, so no file is skipped.
            let mime = attachment
                .content_type
                .as_deref()
                .and_then(|raw| MimeType::new(raw).ok())
                .or_else(|| MimeType::new(UNTYPED).ok())?;
            Some(DiscordAttachment {
                attachment: Attachment {
                    kind: kind_of(attachment.content_type.as_deref(), voice),
                    mime,
                    size: Some(attachment.size),
                    platform_ref: PlatformRef::from(attachment.id.get()),
                },
                url: attachment.url.clone(),
            })
        })
        .collect()
}

/// The kind of a file of media type `content_type`. A voice message is
/// Discord's recorded speech, flagged on the message, not on its audio file.
fn kind_of(content_type: Option<&str>, voice: bool) -> AttachmentKind {
    let family = content_type.and_then(|raw| raw.split('/').next()).unwrap_or_default();
    match family {
        "audio" if voice => AttachmentKind::Voice,
        "audio" => AttachmentKind::Audio,
        "image" => AttachmentKind::Image,
        "video" => AttachmentKind::Video,
        _ => AttachmentKind::Document,
    }
}
