//! Visual rows and vertical cursor movement for freeform question answers.

use std::num::NonZeroUsize;

use trogonai_harness_text::width::{display_unit_at, prefix_by_width, visible_width};

/// Vertical cursor direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Previous visual row.
    Up,
    /// Next visual row.
    Down,
}

/// Byte boundaries of one visual row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line {
    /// First content byte.
    pub start: usize,
    /// Exclusive content end, excluding a newline.
    pub content_end: usize,
    /// First byte of the following row.
    pub next_start: usize,
    /// Whether a newline terminates this row.
    pub hard_break: bool,
    /// Whether this is an empty cursor row after the buffer.
    pub synthetic: bool,
}

/// Result of moving between visual rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorMove {
    /// Resulting byte position.
    pub cursor: usize,
    /// Column retained across repeated vertical movement.
    pub preferred_column: usize,
    /// Whether a neighboring row was available.
    pub moved: bool,
}

mod constants;
pub use constants::OPTION_ROW_INDENT;

/// Width of an option's indentation and one-based ordinal.
pub fn option_prefix_width(index: usize) -> usize {
    // Only `usize::MAX` saturates, and its ordinal has as many digits as the one past it.
    let ordinal = NonZeroUsize::MIN.saturating_add(index);
    let ordinal_width = ordinal.ilog10() as usize + 3;
    OPTION_ROW_INDENT.len() + if ordinal_width <= 16 { ordinal_width } else { 0 }
}

/// Positive width available to the answer after its option prefix.
pub fn content_width(choice_index: usize, row_budget: usize) -> NonZeroUsize {
    NonZeroUsize::new(row_budget.saturating_sub(option_prefix_width(choice_index))).unwrap_or(NonZeroUsize::MIN)
}

/// Clamp a byte cursor to the preceding UTF-8 boundary.
pub fn normalized_cursor(buffer: &str, cursor: usize) -> usize {
    trogonai_harness_text::boundary::backward_boundary(buffer, cursor)
}

/// Find the next visual row beginning at a UTF-8 boundary.
pub fn next_line(buffer: &str, start: usize, width: NonZeroUsize) -> Line {
    if start >= buffer.len() {
        return Line {
            start: buffer.len(),
            content_end: buffer.len(),
            next_start: buffer.len(),
            hard_break: false,
            synthetic: true,
        };
    }
    let segment_end = buffer[start..].find('\n').map_or(buffer.len(), |n| start + n);
    let segment = &buffer[start..segment_end];
    let prefix = prefix_by_width(segment, width.get());
    if prefix.len() < segment.len() {
        let end = if prefix.is_empty() {
            (start + display_unit_at(buffer, start).byte_len()).min(segment_end)
        } else {
            start + prefix.len()
        };
        return Line {
            start,
            content_end: end,
            next_start: end,
            hard_break: false,
            synthetic: false,
        };
    }
    let hard_break = segment_end < buffer.len();
    Line {
        start,
        content_end: segment_end,
        next_start: segment_end + usize::from(hard_break),
        hard_break,
        synthetic: false,
    }
}

/// Number of visual rows, including an occupied trailing cursor row.
pub fn line_count(buffer: &str, cursor: usize, width: NonZeroUsize) -> usize {
    if buffer.is_empty() {
        return 1;
    }
    let mut count = 0;
    let mut start = 0;
    let mut last_width = 0;
    let mut trailing_hard_break = false;
    while start < buffer.len() {
        let line = next_line(buffer, start, width);
        count += 1;
        last_width = visible_width(&buffer[line.start..line.content_end]);
        trailing_hard_break = line.hard_break && line.next_start == buffer.len();
        start = line.next_start;
    }
    count
        + usize::from(
            trailing_hard_break || (normalized_cursor(buffer, cursor) == buffer.len() && last_width == width.get()),
        )
}

/// Move vertically while preserving the preferred display column.
pub fn move_cursor(
    buffer: &str,
    cursor: usize,
    width: NonZeroUsize,
    direction: Direction,
    preferred_column: Option<usize>,
) -> CursorMove {
    let cursor = normalized_cursor(buffer, cursor);
    let mut previous = None;
    let mut line = next_line(buffer, 0, width);
    loop {
        if line_owns_cursor(buffer, line, cursor, width) {
            let column = preferred_column.unwrap_or_else(|| {
                if line.synthetic {
                    0
                } else {
                    visible_width(&buffer[line.start..cursor])
                }
            });
            let target = match direction {
                Direction::Up => previous,
                Direction::Down => advance_line(buffer, line, width),
            };
            return CursorMove {
                cursor: target.map_or(cursor, |target| cursor_at_column(buffer, target, column, width)),
                preferred_column: column,
                moved: target.is_some(),
            };
        }
        let Some(next) = advance_line(buffer, line, width) else {
            break;
        };
        previous = Some(line);
        line = next;
    }
    CursorMove {
        cursor,
        preferred_column: preferred_column.unwrap_or(0),
        moved: false,
    }
}

fn advance_line(buffer: &str, line: Line, width: NonZeroUsize) -> Option<Line> {
    if line.synthetic {
        return None;
    }
    if line.next_start < buffer.len() {
        return Some(next_line(buffer, line.next_start, width));
    }
    if (line.hard_break && line.next_start == buffer.len())
        || (!line.hard_break
            && line.content_end == buffer.len()
            && visible_width(&buffer[line.start..line.content_end]) == width.get())
    {
        return Some(next_line(buffer, buffer.len(), width));
    }
    None
}

fn line_owns_cursor(buffer: &str, line: Line, cursor: usize, width: NonZeroUsize) -> bool {
    if line.synthetic {
        return cursor == line.start;
    }
    if cursor < line.start || cursor > line.content_end {
        return false;
    }
    cursor < line.content_end || line.hard_break || advance_line(buffer, line, width).is_none()
}

fn cursor_at_column(buffer: &str, line: Line, target: usize, width: NonZeroUsize) -> usize {
    if line.synthetic || target == 0 {
        return line.start;
    }
    let mut cursor = line.start;
    let mut column = 0;
    let mut last_owned = line.start;
    while cursor < line.content_end {
        let unit = display_unit_at(buffer, cursor);
        if column + unit.cell_width() > target {
            break;
        }
        cursor += unit.byte_len();
        column += unit.cell_width();
        if line_owns_cursor(buffer, line, cursor, width) {
            last_owned = cursor;
        }
        if column >= target {
            break;
        }
    }
    last_owned
}

#[cfg(test)]
mod tests;
