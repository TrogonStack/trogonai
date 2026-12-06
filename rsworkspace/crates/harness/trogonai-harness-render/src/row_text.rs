//! Width-aware construction of single terminal rows.

use std::fmt::Write as _;

use trogonai_harness_text::width::{
    ansi_sequence_end, display_unit_at, prefix_by_width, suffix_by_width, visible_width, visible_width_ignoring_ansi,
};

use crate::facade::{RESET_STYLE, RenderTheme};

/// Builds a styled divider spanning `width` terminal cells.
#[must_use]
pub fn compose_divider_row(theme: &RenderTheme, width: u16) -> String {
    let mut row =
        String::with_capacity(theme.divider_style.len() + usize::from(width) * '─'.len_utf8() + RESET_STYLE.len());
    row.push_str(&theme.divider_style);
    row.extend(std::iter::repeat_n('─', usize::from(width)));
    row.push_str(RESET_STYLE);
    row
}

/// Appends as many complete display units as fit in `width` cells.
///
/// ANSI sequences are retained without consuming cells, and line breaks are
/// projected as spaces.
pub fn append_clipped(out: &mut String, text: &str, width: u16) {
    let width = usize::from(width);
    if width == 0 {
        return;
    }

    let mut visible = 0;
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] == 0x1b {
            let end = ansi_sequence_end(text, index);
            out.push_str(&text[index..end]);
            index = end;
            continue;
        }
        if matches!(text.as_bytes()[index], b'\n' | b'\r') {
            if visible + 1 > width {
                break;
            }
            out.push(' ');
            visible += 1;
            index += 1;
            continue;
        }

        let unit = display_unit_at(text, index);
        if unit.byte_len() == 0 || visible + unit.cell_width() > width {
            break;
        }
        out.push_str(&text[index..index + unit.byte_len()]);
        visible += unit.cell_width();
        index += unit.byte_len();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EllipsisPlacement {
    Trailing,
    Middle,
    PrefixBiased,
}

/// Appends a single-line projection, placing an ellipsis at the end when cut.
pub fn append_single_line_ellipsized(out: &mut String, text: &str, width: usize) {
    append_projected_single_line(out, text, width, EllipsisPlacement::Trailing);
}

/// Appends a single-line projection, placing an ellipsis between its head and tail.
pub fn append_single_line_middle_ellipsized(out: &mut String, text: &str, width: usize) {
    append_projected_single_line(out, text, width, EllipsisPlacement::Middle);
}

/// Appends a single-line projection that gives three quarters of its budget to the prefix.
pub fn append_single_line_prefix_biased_ellipsized(out: &mut String, text: &str, width: usize) {
    append_projected_single_line(out, text, width, EllipsisPlacement::PrefixBiased);
}

fn append_projected_single_line(out: &mut String, text: &str, width: usize, placement: EllipsisPlacement) {
    if width == 0 {
        return;
    }

    let normalized = text.replace(['\n', '\r'], " ");
    if visible_width(&normalized) <= width {
        out.push_str(&normalized);
        return;
    }
    if width == 1 {
        out.push('…');
        return;
    }

    let content_width = width - 1;
    match placement {
        EllipsisPlacement::Trailing => {
            out.push_str(prefix_by_width(&normalized, content_width));
            out.push('…');
        }
        EllipsisPlacement::Middle => {
            let prefix_width = content_width.div_ceil(2);
            let suffix_width = content_width - prefix_width;
            out.push_str(prefix_by_width(&normalized, prefix_width));
            out.push('…');
            out.push_str(suffix_by_width(&normalized, suffix_width));
        }
        EllipsisPlacement::PrefixBiased => {
            let prefix_width = content_width - content_width / 4;
            let suffix_width = content_width - prefix_width;
            out.push_str(prefix_by_width(&normalized, prefix_width));
            out.push('…');
            out.push_str(suffix_by_width(&normalized, suffix_width));
        }
    }
}

/// Appends an ANSI cursor-position sequence for the one-indexed absolute column.
pub fn append_absolute_column(out: &mut String, column: u16) {
    write!(out, "\x1b[{column}G").expect("writing to a string cannot fail");
}

/// Pads `out` with spaces until its visible width reaches `target_column`.
///
/// Does nothing when the row is already at or past the column.
pub fn append_spaces_to_column(out: &mut String, target_column: usize) {
    let current = visible_width_ignoring_ansi(out);
    out.extend(std::iter::repeat_n(' ', target_column.saturating_sub(current)));
}

#[cfg(test)]
mod tests;
