//! Downscaling an oversized-but-decodable image instead of withholding it.
//!
//! [`crate::admission`] withholds a bad image from a batch rather than
//! failing the whole submission; this module is the host-owned service that
//! lets a capture surface try harder before reaching for that withholding at
//! all. An image that is merely too big for the destination provider, but
//! decodes cleanly, does not have to be thrown away: it can be shrunk to fit.
//! An image that will not decode, or is not a format the runtime ever hands a
//! provider, still gets withheld; this module never guesses at arbitrary
//! bytes.
//!
//! Original bytes are never touched. [`admit_for_provider`] takes a
//! borrowed slice and only ever produces new, derived bytes; persistence in
//! [`crate::store`] is unaffected.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Limits};
use sha2::{Digest, Sha256};

use crate::image_data::supported_media_type;
use trogonai_harness_types::ProviderImageLimits;

mod constants;
use constants::{
    BYTE_ESTIMATE_MARGIN, DECODE_SCRATCH_MULTIPLIER, MAX_DECODED_PIXELS, MAX_DOWNSCALE_ATTEMPTS,
    WORST_CASE_BYTES_PER_PIXEL,
};

/// Decoder resource limits applied to every image this module reads.
///
/// `max_alloc` is computed from [`MAX_DECODED_PIXELS`] rather than picked as
/// a round byte figure, so the one number that actually bounds memory use is
/// the one named and tested: a canvas within the per-axis bound below but
/// over the pixel cap (such as 20000x20000) is still rejected here, before
/// the decoder allocates a buffer for it. The per-axis bound stays as a
/// second, independent guard against a single absurd dimension.
fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(MAX_DECODED_PIXELS * WORST_CASE_BYTES_PER_PIXEL * DECODE_SCRATCH_MULTIPLIER);
    limits
}

/// A freshly derived, resized view of an image that did not fit as captured.
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedImageView {
    /// The sha256 digest, as lowercase hex, of the resized bytes.
    pub digest: String,
    /// The resized width, in pixels.
    pub width: u32,
    /// The resized height, in pixels.
    pub height: u32,
    /// The fraction of the original's largest dimension this view was
    /// scaled to.
    pub scale: f64,
    /// The media type the resized bytes were re-encoded as; always the
    /// media type that was asked for.
    pub mime_type: &'static str,
    /// The sha256 digest, as lowercase hex, of the original bytes this view
    /// was derived from.
    pub provenance_digest: String,
}

/// What came of trying to fit an image to a provider's limits.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaAdmission {
    /// The image already satisfies `limits` as captured; nothing to derive.
    FitsAsIs,
    /// The image was decodable but too large; this is the resized view and
    /// its re-encoded bytes.
    Downscaled(DerivedImageView, Vec<u8>),
    /// The image could not be fit to `limits`, with the reason to tell the
    /// person submitting it.
    Withheld(&'static str),
}

/// Fits `original_bytes` to `limits`, downscaling a decodable-but-oversized
/// image rather than withholding it outright.
#[must_use]
pub fn admit_for_provider(original_bytes: &[u8], mime_type: &str, limits: &ProviderImageLimits) -> MediaAdmission {
    if !supported_media_type(mime_type) {
        return MediaAdmission::Withheld("unsupported image format");
    }
    let Some((format, canonical_mime_type)) = format_for_mime_type(mime_type) else {
        return MediaAdmission::Withheld("unsupported image format");
    };

    let Ok(reader) = image::ImageReader::new(Cursor::new(original_bytes)).with_guessed_format() else {
        return MediaAdmission::Withheld("image could not be read");
    };
    let mut reader = reader;
    reader.limits(decode_limits());
    let Ok(decoded) = reader.decode() else {
        return MediaAdmission::Withheld("image could not be decoded");
    };

    let width = decoded.width();
    let height = decoded.height();
    let within_bytes = original_bytes.len() <= limits.max_encoded_bytes;
    let within_dimensions = limits.max_dimension_px.is_none_or(|max| width <= max && height <= max);
    if within_bytes && within_dimensions {
        return MediaAdmission::FitsAsIs;
    }

    let provenance_digest = digest_hex(original_bytes);
    fit_decoded(&decoded, original_bytes.len(), format, limits)
        .admission
        .finish(canonical_mime_type, provenance_digest)
}

/// What fitting a decoded image came to, and how many encodes it cost.
struct Fitted {
    admission: Fit,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only the tests hold the encode count to a bound")
    )]
    attempts: u32,
}

enum Fit {
    Encoded {
        width: u32,
        height: u32,
        scale: f64,
        bytes: Vec<u8>,
    },
    Withheld(&'static str),
}

impl Fit {
    fn finish(self, mime_type: &'static str, provenance_digest: String) -> MediaAdmission {
        match self {
            Self::Encoded {
                width,
                height,
                scale,
                bytes,
            } => {
                let view = DerivedImageView {
                    digest: digest_hex(&bytes),
                    width,
                    height,
                    scale,
                    mime_type,
                    provenance_digest,
                };
                MediaAdmission::Downscaled(view, bytes)
            }
            Self::Withheld(reason) => MediaAdmission::Withheld(reason),
        }
    }
}

/// The scale the first attempt starts from: the tighter of what the pixel
/// ceiling and the byte ceiling each allow, never above the original.
fn starting_scale(width: u32, height: u32, original_len: usize, limits: &ProviderImageLimits) -> f64 {
    let for_pixels = limits
        .max_dimension_px
        .map_or(1.0, |max| f64::from(max) / f64::from(width.max(height)));
    let for_bytes = if original_len > limits.max_encoded_bytes {
        (limits.max_encoded_bytes as f64 / original_len as f64).sqrt() * BYTE_ESTIMATE_MARGIN
    } else {
        1.0
    };
    for_pixels.min(for_bytes).min(1.0)
}

fn fit_decoded(
    decoded: &DynamicImage,
    original_len: usize,
    format: ImageFormat,
    limits: &ProviderImageLimits,
) -> Fitted {
    let (width, height) = (decoded.width(), decoded.height());
    let mut scale = starting_scale(width, height, original_len, limits);
    for attempt in 1..=MAX_DOWNSCALE_ATTEMPTS {
        let target_width = scaled_dimension(width, scale);
        let target_height = scaled_dimension(height, scale);
        // `thumbnail_exact` samples each output pixel from one bounded input
        // region rather than running `resize_exact`'s full convolution:
        // fitting a provider's ceilings does not need thumbnail-grade
        // filtering.
        let encoded = if target_width == width && target_height == height {
            encode_as(decoded, format)
        } else {
            encode_as(&decoded.thumbnail_exact(target_width, target_height), format)
        };
        let Some(bytes) = encoded else {
            return Fitted {
                admission: Fit::Withheld("image could not be re-encoded after downscaling"),
                attempts: attempt,
            };
        };
        if bytes.len() <= limits.max_encoded_bytes {
            return Fitted {
                admission: Fit::Encoded {
                    width: target_width,
                    height: target_height,
                    scale,
                    bytes,
                },
                attempts: attempt,
            };
        }
        scale /= 2.0;
    }
    Fitted {
        admission: Fit::Withheld("image exceeds the provider's size limit even after downscaling"),
        attempts: MAX_DOWNSCALE_ATTEMPTS,
    }
}

/// Shrinks `scale` into a pixel count, floored and never below one pixel.
fn scaled_dimension(original: u32, scale: f64) -> u32 {
    let scaled = (f64::from(original) * scale).floor();
    if scaled < 1.0 { 1 } else { scaled as u32 }
}

/// Which [`ImageFormat`] this crate's supported mime types re-encode as,
/// paired with the canonical static spelling of that mime type.
fn format_for_mime_type(mime_type: &str) -> Option<(ImageFormat, &'static str)> {
    match mime_type {
        "image/png" => Some((ImageFormat::Png, "image/png")),
        "image/jpeg" => Some((ImageFormat::Jpeg, "image/jpeg")),
        "image/gif" => Some((ImageFormat::Gif, "image/gif")),
        "image/webp" => Some((ImageFormat::WebP, "image/webp")),
        _ => None,
    }
}

/// Encodes `image` as `format` into fresh bytes, or `None` on a codec error.
fn encode_as(image: &DynamicImage, format: ImageFormat) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    image.write_to(&mut Cursor::new(&mut buffer), format).ok()?;
    Some(buffer)
}

/// The bytes as a lowercase sha256 hex digest.
fn digest_hex(bytes: &[u8]) -> String {
    trogonai_harness_types::hex::encode(&Sha256::digest(bytes))
}

#[cfg(test)]
mod tests;
