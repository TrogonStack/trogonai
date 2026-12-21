//! What an image looks like once it reaches a terminal.
//!
//! The badge is an OSC 8 hyperlink around `[Image N]`, so clicking it opens the
//! file. The path goes in percent-encoded, which is what keeps a space or a
//! quote in a filename from ending the link early.

use std::fmt;

use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::span::ImageToken;

mod constants;
pub use constants::{IMAGE_CORRUPT_NOTICE, IMAGE_MISSING_NOTICE, IMAGE_TOO_LARGE_NOTICE, MAX_IMAGE_BYTES};

/// The attachment `id` names, if the list has one.
#[must_use]
pub fn find_by_id(attachments: &[ImageAttachment], id: usize) -> Option<&ImageAttachment> {
    attachments.iter().find(|attachment| attachment.id == id)
}

/// Writes the badge for `image_id`, linking to `abs_path`.
///
/// # Errors
///
/// Forwards whatever the destination reports.
pub fn write_image_badge<W: fmt::Write>(writer: &mut W, image_id: usize, abs_path: &str) -> fmt::Result {
    writer.write_str("\x1b]8;;file://")?;
    write_percent_encoded_path(writer, abs_path)?;
    write!(writer, "\x1b\\[Image {image_id}]\x1b]8;;\x1b\\")
}

/// Writes the badge for `image_id` with its label cut to `max_cells`.
///
/// The link itself is never cut, only the text inside it: a truncated `file://`
/// URL would still be a link, to the wrong file.
///
/// # Errors
///
/// Forwards whatever the destination reports.
pub fn write_image_badge_clipped<W: fmt::Write>(
    writer: &mut W,
    image_id: usize,
    abs_path: &str,
    max_cells: usize,
) -> fmt::Result {
    if max_cells == 0 {
        return Ok(());
    }

    let label = format!("[Image {image_id}]");
    let clipped = trogonai_harness_text::width::prefix_by_width(&label, max_cells);

    writer.write_str("\x1b]8;;file://")?;
    write_percent_encoded_path(writer, abs_path)?;
    writer.write_str("\x1b\\")?;
    writer.write_str(clipped)?;
    writer.write_str("\x1b]8;;\x1b\\")
}

/// How many cells a badge takes up.
///
/// The hyperlink is a control sequence and occupies nothing, so this counts the
/// label alone.
#[must_use]
pub fn image_badge_visible_width(image_id: usize) -> usize {
    const AROUND: usize = "[Image ".len() + "]".len();
    let mut digits = 1;
    let mut remaining = image_id;
    while remaining >= 10 {
        digits += 1;
        remaining /= 10;
    }
    AROUND + digits
}

/// Where a byte offset into placeholder text lands in the badge text.
///
/// Both texts are the same except at the tokens, so the answer is the offset
/// shifted by however much every earlier token grew or shrank. An offset inside
/// a token has no answer: a placeholder and a badge are each one thing, and half
/// of one does not correspond to half of the other.
///
/// [`None`] is also what a caller gets for two texts that are not rewrites of
/// each other: a different number of tokens, tokens out of order, an empty
/// target token, or an offset past the end.
#[must_use]
pub fn project_offset_through_placeholder_rewrite(
    source_tokens: &[ImageToken],
    target_tokens: &[ImageToken],
    source_len: usize,
    raw_offset: usize,
) -> Option<usize> {
    if source_tokens.len() != target_tokens.len() || raw_offset > source_len {
        return None;
    }

    let mut source_cursor: usize = 0;
    let mut target_cursor: usize = 0;
    for (source, target) in source_tokens.iter().zip(target_tokens) {
        if !source.span.marks_text_in(source_len)
            || source.span.start() < source_cursor
            || target.span.start() < target_cursor
            || target.span.start() >= target.span.end()
        {
            return None;
        }
        if raw_offset <= source.span.start() {
            return target_cursor.checked_add(raw_offset - source_cursor);
        }
        if raw_offset < source.span.end() {
            return None;
        }

        target_cursor = target_cursor.checked_add(source.span.start() - source_cursor)?;
        target_cursor = target_cursor.checked_add(target.span.end() - target.span.start())?;
        source_cursor = source.span.end();
    }
    target_cursor.checked_add(raw_offset - source_cursor)
}

/// Writes a path as the part of a URI after the scheme.
fn write_percent_encoded_path<W: fmt::Write>(writer: &mut W, path: &str) -> fmt::Result {
    for byte in path.bytes() {
        if is_uri_path_safe(byte) {
            writer.write_char(char::from(byte))?;
        } else {
            write!(writer, "%{byte:02X}")?;
        }
    }
    Ok(())
}

/// Whether a byte may stand for itself in a URI path.
const fn is_uri_path_safe(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
}

#[cfg(test)]
mod tests;
