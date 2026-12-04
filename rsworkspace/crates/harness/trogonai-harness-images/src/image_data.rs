//! Validation shared by every surface that admits a tool image.

use thiserror::Error;
use trogonai_harness_text::base64;

mod constants;
pub use constants::{MAX_ENCODED_IMAGE_BYTES, MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES};

/// What went wrong validating or collecting tool images.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ImageDataError {
    /// Base64 data is malformed or does not match the declared media type.
    #[error("invalid image")]
    InvalidImage,
    /// The image count or cumulative encoded size exceeds the limit.
    #[error("image limit exceeded")]
    ImageLimitExceeded,
    /// Decoded bytes do not match any supported image format.
    #[error("unsupported image type")]
    UnsupportedImageType,
}

/// Whether this media type can be delivered as a model image.
#[must_use]
pub fn supported_media_type(mime_type: &str) -> bool {
    matches!(mime_type, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

/// Whether base64 data contains the image type it declares.
///
/// # Errors
///
/// Returns [`ImageDataError`] when the payload is empty, too large, not base64,
/// does not decode to a supported format, or does not match `mime_type`.
pub fn validate_image(encoded: &str, mime_type: &str) -> Result<(), ImageDataError> {
    if encoded.is_empty() || encoded.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(ImageDataError::ImageLimitExceeded);
    }
    let bytes = base64::decode(encoded).map_err(|_| ImageDataError::InvalidImage)?;
    let Some(detected) = detect_media_type_from_bytes(&bytes) else {
        return Err(ImageDataError::UnsupportedImageType);
    };
    if detected != mime_type {
        return Err(ImageDataError::InvalidImage);
    }
    Ok(())
}

/// Names the image format a file's opening bytes claim to be.
#[must_use]
pub fn detect_media_type_from_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        return Some("image/webp");
    }
    None
}

#[cfg(test)]
mod tests;
