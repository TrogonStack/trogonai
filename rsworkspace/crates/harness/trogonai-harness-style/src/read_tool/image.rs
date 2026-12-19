//! Image detection and attachment for a Pi file read.
//!
//! Pi converts BMPs to PNG so the host can deliver them as model images.

use std::io::Cursor;

use image::codecs::{bmp::BmpDecoder, png::PngEncoder};
use image::{DynamicImage, ImageDecoder};
use trogonai_harness_images::{MAX_ENCODED_IMAGE_BYTES, detect_media_type_from_bytes};
use trogonai_harness_text::base64;
use trogonai_harness_types::ToolImage;

use super::ReadPresentation;
use super::constants::{BMP_OMITTED, MAX_FILE_BYTES};

/// What a file's opening bytes claim to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageKind {
    /// A format the host can deliver as a model image.
    Attachable(&'static str),
    /// A BMP, which needs conversion before attachment.
    Bmp,
}

/// The image kind `bytes` claim, when they claim one.
#[must_use]
pub(super) fn detect(bytes: &[u8]) -> Option<ImageKind> {
    if let Some(mime) = detect_media_type_from_bytes(bytes) {
        return Some(ImageKind::Attachable(mime));
    }
    is_bmp(bytes).then_some(ImageKind::Bmp)
}

/// The model-facing result of reading an image file.
#[must_use]
pub(super) fn image_outcome(bytes: &[u8], kind: ImageKind, presentation: ReadPresentation) -> (String, Vec<ToolImage>) {
    match kind {
        ImageKind::Bmp => {
            if presentation == ReadPresentation::Pi
                && let Some(png) = bmp_to_png(bytes)
            {
                return (
                    "Read image file [image/png]\n[Image converted from image/bmp to image/png.]".to_owned(),
                    vec![ToolImage {
                        data: base64::encode(&png),
                        mime_type: "image/png".to_owned(),
                    }],
                );
            }
            (format!("Read image file [image/bmp]\n{BMP_OMITTED}"), Vec::new())
        }
        ImageKind::Attachable(mime) => {
            if bytes.len() > MAX_ENCODED_IMAGE_BYTES / 4 * 3 {
                (
                    format!(
                        "Read image file [{mime}]\n[image not attached: {mime} is {} bytes]",
                        bytes.len()
                    ),
                    Vec::new(),
                )
            } else {
                (
                    format!("Read image file [{mime}]"),
                    vec![ToolImage {
                        data: base64::encode(bytes),
                        mime_type: mime.to_owned(),
                    }],
                )
            }
        }
    }
}

fn bmp_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoder = BmpDecoder::new(Cursor::new(bytes)).ok()?;
    if !(1..=MAX_FILE_BYTES).contains(&decoder.total_bytes()) {
        return None;
    }
    let image = DynamicImage::from_decoder(decoder).ok()?;
    // Reserve a sentinel byte so a short write during PNG finalization cannot
    // leave a truncated attachment that appears to fit the base64 budget.
    let limit = MAX_ENCODED_IMAGE_BYTES / 4 * 3;
    let mut png = vec![0; limit + 1];
    let mut output = Cursor::new(png.as_mut_slice());
    image.write_with_encoder(PngEncoder::new(&mut output)).ok()?;
    let length = usize::try_from(output.position()).ok()?;
    png.truncate(length);
    (length <= limit).then_some(png)
}

fn is_bmp(bytes: &[u8]) -> bool {
    if bytes.len() < 26 || !bytes.starts_with(b"BM") {
        return false;
    }
    let declared = read_u32_le(bytes, 2);
    let pixel_offset = read_u32_le(bytes, 10);
    let dib = read_u32_le(bytes, 14);
    if dib > 124 {
        return false;
    }
    if declared != 0 && declared < 26 {
        return false;
    }
    if pixel_offset < 14 + dib {
        return false;
    }
    if declared != 0 && pixel_offset >= declared {
        return false;
    }
    let (planes, bits) = if dib == 12 {
        (read_u16_le(bytes, 22), read_u16_le(bytes, 24))
    } else if (40..=124).contains(&dib) {
        if bytes.len() < 30 {
            return false;
        }
        (read_u16_le(bytes, 26), read_u16_le(bytes, 28))
    } else {
        return false;
    };
    planes == 1 && matches!(bits, 1 | 4 | 8 | 16 | 24 | 32)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from(*bytes.get(offset).unwrap_or(&0)) + (u32::from(*bytes.get(offset + 1).unwrap_or(&0)) << 8)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from(*bytes.get(offset).unwrap_or(&0))
        + (u32::from(*bytes.get(offset + 1).unwrap_or(&0)) << 8)
        + (u32::from(*bytes.get(offset + 2).unwrap_or(&0)) << 16)
        + (u32::from(*bytes.get(offset + 3).unwrap_or(&0)) << 24)
}
