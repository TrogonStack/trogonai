#[cfg(test)]
mod tests;

use teloxide::types::{FileMeta, Message};
use trogon_channel::{Attachment, AttachmentKind, EventFieldError, MimeType, PlatformRef};

use crate::constants::UNREPORTED_SIZE;

/// Why a message's file cannot be named.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("Telegram's file handle cannot be a key")]
    Handle(#[source] trogon_channel::EndpointError),
    #[error("Telegram's media type is not one")]
    Mime(#[source] EventFieldError),
}

/// The file in `message`, if it has one, as the attachment it announces. A
/// photo comes in several sizes; the largest is the photo. Kinds without a
/// media type of their own get the one Telegram always uses for them, and
/// any other file Telegram labels with none is untyped.
pub fn media_of(message: &Message) -> Option<Result<Attachment, MediaError>> {
    let (kind, meta, mime, fallback): (_, &FileMeta, _, _) = if let Some(sizes) = message.photo() {
        let largest = sizes
            .iter()
            .max_by_key(|size| u64::from(size.width) * u64::from(size.height))?;
        (AttachmentKind::Image, &largest.file, None, Some("image/jpeg"))
    } else if let Some(document) = message.document() {
        (
            AttachmentKind::Document,
            &document.file,
            document.mime_type.as_ref(),
            None,
        )
    } else if let Some(voice) = message.voice() {
        (AttachmentKind::Voice, &voice.file, voice.mime_type.as_ref(), None)
    } else if let Some(audio) = message.audio() {
        (AttachmentKind::Audio, &audio.file, audio.mime_type.as_ref(), None)
    } else if let Some(video) = message.video() {
        (AttachmentKind::Video, &video.file, video.mime_type.as_ref(), None)
    } else if let Some(note) = message.video_note() {
        (AttachmentKind::Video, &note.file, None, Some("video/mp4"))
    } else {
        let animation = message.animation()?;
        (
            AttachmentKind::Video,
            &animation.file,
            animation.mime_type.as_ref(),
            None,
        )
    };
    let mime = mime.map_or_else(
        || fallback.unwrap_or(MimeType::UNTYPED).to_string(),
        ToString::to_string,
    );
    Some(attachment(kind, meta, mime))
}

fn attachment(kind: AttachmentKind, meta: &FileMeta, mime: String) -> Result<Attachment, MediaError> {
    Ok(Attachment {
        kind,
        mime: MimeType::new(mime).map_err(MediaError::Mime)?,
        size: reported_size(meta),
        platform_ref: PlatformRef::new(&meta.id.0).map_err(MediaError::Handle)?,
    })
}

/// A file's size, where Telegram says.
pub fn reported_size(meta: &FileMeta) -> Option<u64> {
    (meta.size != UNREPORTED_SIZE).then(|| u64::from(meta.size))
}
