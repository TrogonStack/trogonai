//! The `[Image #N]` token: how it is written, and how it is found again.

use std::fmt;

mod constants;
pub use constants::IMAGE_PLACEHOLDER_PREFIX;

/// Where a placeholder sits in some text, and which image it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePlaceholderSpan {
    /// Byte offset of the opening `[`.
    pub start: usize,
    /// Byte offset one past the closing `]`.
    pub end: usize,
    /// Catalog id the placeholder names.
    pub id: usize,
}

/// A placeholder recognized at a known offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePlaceholderMatch {
    /// Catalog id the placeholder names.
    pub id: usize,
    /// Length of the placeholder in bytes.
    pub length: usize,
}

/// Writes the placeholder that stands for `id`.
///
/// # Errors
///
/// Forwards whatever the destination reports.
pub fn write_image_placeholder<W: fmt::Write>(writer: &mut W, id: usize) -> fmt::Result {
    write!(writer, "{IMAGE_PLACEHOLDER_PREFIX}{id}]")
}

/// Returns the placeholder that stands for `id`.
#[must_use]
pub fn image_placeholder(id: usize) -> String {
    format!("{IMAGE_PLACEHOLDER_PREFIX}{id}]")
}

/// Recognizes a placeholder beginning exactly at `start`.
///
/// An id too large to represent is not a placeholder rather than an overflow:
/// text is arbitrary and a caller scanning it must not be able to trap.
#[must_use]
pub fn match_image_placeholder(text: &str, start: usize) -> Option<ImagePlaceholderMatch> {
    let bytes = text.as_bytes();
    let rest = bytes.get(start..)?;
    let digits = rest.strip_prefix(IMAGE_PLACEHOLDER_PREFIX.as_bytes())?;

    let mut id: usize = 0;
    let mut seen = 0usize;
    for &byte in digits {
        if !byte.is_ascii_digit() {
            break;
        }
        id = id.checked_mul(10)?.checked_add(usize::from(byte - b'0'))?;
        seen += 1;
    }
    if seen == 0 || digits.get(seen) != Some(&b']') {
        return None;
    }
    Some(ImagePlaceholderMatch {
        id,
        length: IMAGE_PLACEHOLDER_PREFIX.len() + seen + 1,
    })
}

/// Returns the placeholder containing `cursor`, if the cursor sits inside one.
///
/// A cursor one past the closing `]` is outside, not inside; use
/// [`image_placeholder_span_ending_at`] for that.
#[must_use]
pub fn enclosing_image_placeholder(text: &str, cursor: usize) -> Option<ImagePlaceholderSpan> {
    let bytes = text.as_bytes();
    let mut scan = cursor.min(bytes.len());
    while scan > 0 {
        scan -= 1;
        if bytes[scan] != b'[' {
            continue;
        }
        let Some(found) = match_image_placeholder(text, scan) else {
            continue;
        };
        let end = scan + found.length;
        if cursor > end {
            return None;
        }
        return Some(ImagePlaceholderSpan {
            start: scan,
            end,
            id: found.id,
        });
    }
    None
}

/// Returns the placeholder starting at `byte_offset`.
///
/// What cursor-right consults to step over a whole token.
#[must_use]
pub fn image_placeholder_span_starting_at(text: &str, byte_offset: usize) -> Option<ImagePlaceholderSpan> {
    if text.as_bytes().get(byte_offset) != Some(&b'[') {
        return None;
    }
    let found = match_image_placeholder(text, byte_offset)?;
    Some(ImagePlaceholderSpan {
        start: byte_offset,
        end: byte_offset + found.length,
        id: found.id,
    })
}

/// Returns the placeholder whose closing `]` is the byte before `byte_offset`.
///
/// What cursor-left consults to step back over a whole token.
#[must_use]
pub fn image_placeholder_span_ending_at(text: &str, byte_offset: usize) -> Option<ImagePlaceholderSpan> {
    let bytes = text.as_bytes();
    if byte_offset == 0 || byte_offset > bytes.len() || bytes[byte_offset - 1] != b']' {
        return None;
    }
    let mut scan = byte_offset;
    while scan > 0 {
        scan -= 1;
        if bytes[scan] != b'[' {
            continue;
        }
        let Some(found) = match_image_placeholder(text, scan) else {
            continue;
        };
        if scan + found.length == byte_offset {
            return Some(ImagePlaceholderSpan {
                start: scan,
                end: byte_offset,
                id: found.id,
            });
        }
        return None;
    }
    None
}

#[cfg(test)]
mod tests;
