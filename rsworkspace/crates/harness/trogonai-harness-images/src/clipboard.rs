//! Pasting a picture that is on the clipboard rather than in a file.

use trogonai_harness_host::{Clipboard, ClipboardError};
use trogonai_harness_types::chat::ImageAttachment;

use crate::badge::MAX_IMAGE_BYTES;
use crate::path_token::detect_media_type_from_bytes;

/// Why nothing was pasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardImageError {
    /// This host has no pasteboard that hands over pictures.
    #[error("this host has no clipboard to paste an image from")]
    Unsupported,
    /// There is a pasteboard and no picture on it.
    #[error("there is no image on the clipboard")]
    NoImage,
    /// The picture is past the ceiling a provider will take.
    #[error("that image exceeds the size a request may carry")]
    TooLarge,
    /// The bytes are not a format anybody here can send.
    #[error("that is not an image format trogonai can send")]
    UnsupportedFormat,
}

impl ClipboardImageError {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unsupported => "Unsupported",
            Self::NoImage => "NoClipboardImage",
            Self::TooLarge => "ImageTooLarge",
            Self::UnsupportedFormat => "UnsupportedImageType",
        }
    }
}

impl From<ClipboardError> for ClipboardImageError {
    fn from(error: ClipboardError) -> Self {
        match error {
            ClipboardError::Unsupported => Self::Unsupported,
            ClipboardError::Failed => Self::NoImage,
        }
    }
}

/// A picture taken off the clipboard, before it has an id or a snapshot.
///
/// The bytes travel with the attachment because they are the only copy: there
/// is no path anybody could read them back from, so whatever admits the image
/// into a turn has to be handed them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    /// What the image is, so far as anything knows before it is captured.
    pub attachment: ImageAttachment,
    /// The picture itself.
    pub bytes: Vec<u8>,
}

impl ClipboardImage {
    /// The attachment, leaving the bytes behind.
    #[must_use]
    pub fn into_attachment(self) -> ImageAttachment {
        self.attachment
    }
}

/// Takes whatever picture is on the clipboard.
///
/// # Errors
///
/// Returns [`ClipboardImageError`] naming why there is nothing to paste.
pub async fn load_clipboard_image(clipboard: &dyn Clipboard) -> Result<ClipboardImage, ClipboardImageError> {
    let Some(bytes) = clipboard.image().await? else {
        return Err(ClipboardImageError::NoImage);
    };
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ClipboardImageError::TooLarge);
    }
    let media_type = detect_media_type_from_bytes(&bytes)
        .ok_or(ClipboardImageError::UnsupportedFormat)?
        .to_owned();
    Ok(ClipboardImage {
        attachment: ImageAttachment {
            id: 0,
            path: String::new(),
            media_type,
            snapshot_path: None,
            snapshot_sha256: None,
        },
        bytes,
    })
}

#[cfg(test)]
mod tests;
