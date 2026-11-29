//! Laying a marked line out inside a terminal's width.

use trogonai_harness_text::width::{display_unit_at, prefix_by_width, trim_break_whitespace, visible_width};

/// The message under a marker, wrapped to the terminal's width.
///
/// Continuation lines are indented to the marker's width so the message reads
/// as one block rather than as one marked line followed by unmarked ones.
#[must_use]
pub fn marked_line(marker_prefix: &str, message: &str, columns: u16) -> String {
    let safe_columns = usize::from(columns).max(1);
    let continuation = " ".repeat(visible_width(marker_prefix).max(1));

    let mut out = String::new();
    let mut remaining = message;
    let mut first = true;
    while !remaining.is_empty() {
        let prefix = if first { marker_prefix } else { &continuation };
        let prefix_width = visible_width(prefix);
        let available = safe_columns.checked_sub(prefix_width).filter(|room| *room > 0);

        // A budget that holds nothing still has to take something, or the line
        // never advances past the character that does not fit.
        let mut chunk = wrap_cut(remaining, available.unwrap_or(1));
        if chunk.is_empty() {
            let scalar = remaining.chars().next().map_or(1, char::len_utf8);
            chunk = &remaining[..scalar];
        }

        if !first {
            out.push('\n');
        }
        out.push_str(prefix);
        out.push_str(chunk);

        remaining = trim_break_whitespace(&remaining[chunk.len()..]);
        first = false;
    }

    if message.is_empty() {
        out.push_str(marker_prefix);
    }
    out
}

/// Where to break, preferring the last word boundary inside the budget.
///
/// `trogonai_harness_text::width::wrap_cut_ignoring_ansi` is the same walk over text that may
/// carry escape sequences. This one measures every byte, because what it wraps
/// has already been through the terminal-safe encoder and an escape character
/// surviving that would be a literal to show, not a sequence to skip.
fn wrap_cut(text: &str, max_width: usize) -> &str {
    let prefix = prefix_by_width(text, max_width);
    if prefix.len() == text.len() {
        return prefix;
    }

    let mut last_space = None;
    let mut index = 0;
    while index < prefix.len() {
        let unit = display_unit_at(prefix, index);
        if unit.byte_len() == 0 {
            break;
        }
        if matches!(prefix.as_bytes()[index], b' ' | b'\t') {
            last_space = Some(index);
        }
        index += unit.byte_len();
    }
    match last_space {
        Some(space) if space > 0 => &text[..space],
        _ => prefix,
    }
}

#[cfg(test)]
mod tests;
