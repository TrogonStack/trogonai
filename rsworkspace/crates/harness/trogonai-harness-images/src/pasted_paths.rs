//! Turning image paths in pasted text into attachments.

use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::admission::{CaptureAdmission, ImageAdmission, ImageSource, capture_image_attachment_for_admission};
use crate::badge::IMAGE_TOO_LARGE_NOTICE;
use crate::path_token::{is_whitespace, next_shell_token_end, split_image_path_token};
use crate::placeholder::image_placeholder;
use crate::source::{ImageReader, ImageUnreadableError};
use crate::store::SnapshotFailureError;

mod constants;
use constants::TOPIC;

/// A paste with its image paths replaced by placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotedPaste {
    /// The pasted text, placeholders where image paths were.
    pub text: String,
    /// The images the placeholders stand for, in id order.
    pub images: Vec<ImageAttachment>,
}

impl PromotedPaste {
    /// Whether the paste named no image at all.
    #[must_use]
    pub fn attached_nothing(&self) -> bool {
        self.images.is_empty()
    }
}

/// Why a paste could not be promoted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PastePromotionError {
    /// Every id has been handed out, so an image would have nothing to be
    /// called.
    #[error("there are no image ids left to give")]
    NoIdsLeft,
    /// The capture failed in a way nobody has words for.
    #[error(transparent)]
    Capture(#[from] SnapshotFailureError),
}

/// Replaces each image path in `text` with the placeholder of an image the runtime now
/// holds a copy of.
///
/// The first image takes `first_image_id` and each later one the next. An
/// image that is refused is skipped, the person is told why, and its path stays
/// in the text. Nothing is left captured when this fails.
///
/// # Errors
///
/// [`PastePromotionError`] when ids run out or a capture fails unexpectedly.
pub async fn promote_pasted_image_paths(
    admission: &dyn ImageAdmission,
    reader: &ImageReader,
    root: &WorkspaceRoot,
    first_image_id: usize,
    text: &str,
) -> Result<PromotedPaste, PastePromotionError> {
    let bytes = text.as_bytes();
    let mut replacement = String::with_capacity(text.len());
    let mut images: Vec<ImageAttachment> = Vec::new();
    let mut previous = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        while index < bytes.len() && is_whitespace(bytes[index]) {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let start = index;
        index = next_shell_token_end(text, start);
        let Some(token) = split_image_path_token(&text[start..index]) else {
            continue;
        };
        let mut attached = match reader.load_user(root, token.path).await {
            Ok(image) => image,
            Err(ImageUnreadableError::TooLarge) => {
                admission
                    .write_domain_notice(SemanticNotice::new(TOPIC, NoticeTone::Error, IMAGE_TOO_LARGE_NOTICE))
                    .await;
                continue;
            }
            Err(_) => continue,
        };
        let Some(id) = first_image_id.checked_add(images.len()) else {
            admission.discard_image_snapshots(&mut images).await;
            return Err(PastePromotionError::NoIdsLeft);
        };
        attached.id = id;
        match capture_image_attachment_for_admission(admission, &mut attached, ImageSource::AtPath).await {
            Ok(CaptureAdmission::Captured) => {}
            Ok(CaptureAdmission::Rejected | CaptureAdmission::PartiallyWithheld) => continue,
            Err(error) => {
                images.push(attached);
                admission.discard_image_snapshots(&mut images).await;
                return Err(error.into());
            }
        }

        replacement.push_str(&text[previous..start]);
        replacement.push_str(&image_placeholder(id));
        replacement.push_str(token.suffix);
        images.push(attached);
        previous = index;
    }
    replacement.push_str(&text[previous..]);

    Ok(PromotedPaste {
        text: replacement,
        images,
    })
}

#[cfg(test)]
mod tests;
