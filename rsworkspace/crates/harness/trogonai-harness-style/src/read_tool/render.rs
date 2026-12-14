//! How a Pi file read is shown to the model.
//!
//! Rendering is independent of Bash tail shaping: a long selection keeps its
//! head from the requested offset and names the offset to continue from.
//! Later component bindings can call the same functions on bytes they already
//! hold.

use super::constants::{MAX_BYTES, MAX_LINES, OFFSET_FIELD};

/// A text read ready for the model, or why the requested offset is invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RenderedRead {
    /// The text the model sees.
    pub content: String,
}

/// The lines of `text` the call asked for, shaped from the head.
pub(super) fn render_text_read(
    text: &str,
    path: &str,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<RenderedRead, String> {
    // The file counts a final empty position. The display budget counts
    // only lines with content or a terminator.
    let total = text.as_bytes().iter().filter(|&&byte| byte == b'\n').count() + 1;
    let first = offset.unwrap_or(1);
    if first > total {
        return Err(format!(
            "`{OFFSET_FIELD}` {first} is past the end of {path}, which has {total} {}",
            if total == 1 { "line" } else { "lines" }
        ));
    }
    let start = first.saturating_sub(1);
    let end = limit.map_or(total, |count| start.saturating_add(count).min(total));
    let selected = select_lines(text, start, end);
    let first_line_bytes = selected.split('\n').next().map_or(0, str::len);
    if first_line_bytes > MAX_BYTES {
        let path = shell_path(path);
        return Ok(RenderedRead {
            content: format!(
                "[Line {first} is {}, exceeds {} limit. Use bash: sed -n '{first}p' {path} | head -c {MAX_BYTES}]",
                format_size(first_line_bytes),
                format_size(MAX_BYTES)
            ),
        });
    }
    if let Some((head, shown, by_lines)) = truncated_head(selected) {
        let end_line = start + shown;
        let next = end_line.saturating_add(1);
        let note = if by_lines {
            format!("[Showing lines {first}-{end_line} of {total}. Use offset={next} to continue.]")
        } else {
            format!(
                "[Showing lines {first}-{end_line} of {total} ({} limit). Use offset={next} to continue.]",
                format_size(MAX_BYTES)
            )
        };
        return Ok(RenderedRead {
            content: format!("{head}\n\n{note}"),
        });
    }
    if end < total {
        let remaining = total - end;
        let next = end + 1;
        return Ok(RenderedRead {
            content: format!("{selected}\n\n[{remaining} more lines in file. Use offset={next} to continue.]"),
        });
    }
    Ok(RenderedRead {
        content: selected.to_owned(),
    })
}

// Borrow the range directly. A vector of line slices can take hundreds
// of MiB for a file of blank lines, even within the file size cap.
fn select_lines(text: &str, start: usize, end: usize) -> &str {
    let mut breaks = text.match_indices('\n');
    let from = start
        .checked_sub(1)
        .and_then(|n| breaks.nth(n))
        .map_or(0, |(i, _)| i + 1);
    let to = (end - start)
        .checked_sub(1)
        .and_then(|n| breaks.nth(n))
        .map_or(text.len(), |(i, _)| i);
    &text[from..to]
}

fn truncated_head(content: &str) -> Option<(&str, usize, bool)> {
    let mut bytes = 0;
    let mut shown = 0;
    for line in content.split_terminator('\n') {
        let next = bytes + usize::from(shown > 0) + line.len();
        if shown == MAX_LINES || next > MAX_BYTES {
            return Some((&content[..bytes], shown, shown == MAX_LINES));
        }
        bytes = next;
        shown += 1;
    }
    // A final newline alone can exceed the budget.
    (content.len() > MAX_BYTES).then_some((&content[..bytes], shown, true))
}

fn shell_path(path: &str) -> String {
    if !path.starts_with('-') && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b)) {
        return path.to_owned();
    }
    let prefix = if path.starts_with('-') { "./" } else { "" };
    format!("'{prefix}{}'", path.replace('\'', "'\\''"))
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
