//! Turning the `[Image #N]` tokens in stored text back into badges.
//!
//! The text a turn keeps holds placeholders, not badges, so an id stays
//! readable and stays the same length no matter what the terminal can draw.
//! Everything a person reads goes through here first, and a cursor offset into
//! the stored text comes out as an offset into what was drawn.

use std::fmt::{self, Write};

use trogonai_harness_types::chat::ImageAttachment;

use crate::badge::{find_by_id, write_image_badge};
use crate::placeholder::match_image_placeholder;

/// Where the cursor ended up, and whether anything was expanded at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExpandWithBadgesResult {
    /// The offset the incoming cursor maps to in the expanded text, when a
    /// cursor was handed in.
    pub cursor_out: Option<usize>,
    /// Whether at least one placeholder named an image that was there.
    pub expanded_any: bool,
}

/// Whether a badge carries a link to the file it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadgeMode {
    /// Just the label, with no path anywhere in the output.
    Plain,
    /// The label wrapped in a hyperlink to the image on disk.
    Linked,
}

/// Expands every known placeholder in `text` into a plain `[Image N]` label.
///
/// A placeholder naming an image that is not in `images` is left exactly as it
/// was written: an id from a turn whose attachments are gone still reads as the
/// token somebody typed rather than as a badge for the wrong picture.
///
/// # Errors
///
/// Forwards whatever the destination reports.
pub fn expand_placeholders_with_badges<W: Write>(
    writer: &mut W,
    text: &str,
    images: &[ImageAttachment],
    cursor_in: Option<usize>,
) -> Result<ExpandWithBadgesResult, fmt::Error> {
    expand_placeholders_with_badge_mode(writer, text, images, cursor_in, BadgeMode::Plain)
}

/// Expands every known placeholder in `text` into a badge linking to its file.
///
/// # Errors
///
/// Forwards whatever the destination reports.
pub fn expand_placeholders_with_linked_badges<W: Write>(
    writer: &mut W,
    text: &str,
    images: &[ImageAttachment],
    cursor_in: Option<usize>,
) -> Result<ExpandWithBadgesResult, fmt::Error> {
    expand_placeholders_with_badge_mode(writer, text, images, cursor_in, BadgeMode::Linked)
}

/// The one pass both flavours are.
fn expand_placeholders_with_badge_mode<W: Write>(
    writer: &mut W,
    text: &str,
    images: &[ImageAttachment],
    cursor_in: Option<usize>,
    mode: BadgeMode,
) -> Result<ExpandWithBadgesResult, fmt::Error> {
    let bytes = text.as_bytes();
    let mut result = ExpandWithBadgesResult::default();
    let mut written = 0usize;
    let mut scan = 0usize;

    while scan < bytes.len() {
        if let Some(cursor) = cursor_in
            && result.cursor_out.is_none()
            && scan >= cursor
        {
            result.cursor_out = Some(written);
        }

        if bytes[scan] == b'['
            && let Some(found) = match_image_placeholder(text, scan)
        {
            if let Some(image) = find_by_id(images, found.id) {
                result.expanded_any = true;
                let mut badge = String::new();
                match mode {
                    BadgeMode::Plain => write!(&mut badge, "[Image {}]", image.id)?,
                    BadgeMode::Linked => write_image_badge(&mut badge, image.id, &image.path)?,
                }
                writer.write_str(&badge)?;
                written += badge.len();
            } else {
                writer.write_str(&text[scan..scan + found.length])?;
                written += found.length;
            }
            scan += found.length;
            continue;
        }

        let mut end = scan + 1;
        while end < bytes.len() && bytes[end] != b'[' {
            end += 1;
        }
        if let Some(cursor) = cursor_in
            && result.cursor_out.is_none()
            && cursor < end
        {
            result.cursor_out = Some(written + (cursor - scan));
        }
        writer.write_str(&text[scan..end])?;
        written += end - scan;
        scan = end;
    }

    if let Some(cursor) = cursor_in
        && result.cursor_out.is_none()
        && cursor >= bytes.len()
    {
        result.cursor_out = Some(written);
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
