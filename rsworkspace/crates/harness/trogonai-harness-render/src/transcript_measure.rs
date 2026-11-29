//! ANSI-aware terminal row and column measurement for transcript bytes.

use trogonai_harness_text::width::{self, DisplayUnit};

/// The cursor position after walking transcript bytes.
///
/// Both coordinates are one based. The column is wider than the public
/// terminal column type so a final glyph can return one past `u16::MAX`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WalkResult {
    /// Cursor row after consuming the input.
    pub end_row: u32,
    /// One based logical cursor column after consuming the input.
    pub end_col: u32,
}

#[derive(Clone, Copy)]
struct ByteDisplayUnit {
    byte_len: usize,
    cell_width: usize,
}

struct ByteUnitCursor<'a> {
    bytes: &'a [u8],
    valid_start: usize,
    valid_text: &'a str,
}

impl<'a> ByteUnitCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            valid_start: 0,
            valid_text: "",
        }
    }

    fn unit_at(&mut self, index: usize) -> ByteDisplayUnit {
        if index >= self.bytes.len() {
            return ByteDisplayUnit {
                byte_len: 0,
                cell_width: 0,
            };
        }
        if index >= self.valid_start && index < self.valid_start + self.valid_text.len() {
            return self.unit_in_valid_run(index);
        }

        let suffix = &self.bytes[index..];
        let valid_len = std::str::from_utf8(suffix).map_or_else(|error| error.valid_up_to(), str::len);
        if valid_len == 0 {
            self.valid_start = index;
            self.valid_text = "";
            return ByteDisplayUnit {
                byte_len: 1,
                cell_width: 1,
            };
        }
        self.valid_start = index;
        self.valid_text =
            std::str::from_utf8(&suffix[..valid_len]).expect("the prefix before a UTF-8 error is valid UTF-8");
        self.unit_in_valid_run(index)
    }

    fn unit_in_valid_run(&self, index: usize) -> ByteDisplayUnit {
        let unit: DisplayUnit = width::display_unit_at(self.valid_text, index - self.valid_start);
        ByteDisplayUnit {
            byte_len: unit.byte_len(),
            cell_width: unit.cell_width(),
        }
    }
}

/// Walks visual rows without capping the result to the viewport.
#[must_use]
pub fn walk_text(start_row: u32, start_col: u16, bytes: &[u8], cols: u16) -> WalkResult {
    if bytes.is_empty() || cols == 0 {
        return WalkResult {
            end_row: start_row,
            end_col: u32::from(start_col),
        };
    }

    let mut row = start_row;
    let mut col = u32::from(start_col);
    let mut units = ByteUnitCursor::new(bytes);
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == 0x1b {
            index = ansi_sequence_end(bytes, index);
            continue;
        }
        match byte {
            b'\r' => {
                col = 1;
                index += 1;
                continue;
            }
            b'\n' => {
                col = 1;
                row += 1;
                index += 1;
                continue;
            }
            b'\t' => {
                col = next_tab_stop_column(col, cols);
                index += 1;
                continue;
            }
            byte if byte < 32 => {
                index += 1;
                continue;
            }
            _ => {}
        }

        let unit = units.unit_at(index);
        if unit.cell_width == 0 {
            index += unit.byte_len;
            continue;
        }
        let width = u32::try_from(unit.cell_width).expect("display unit width fits u32");
        if should_wrap_at(col, width, cols) {
            col = 1;
            row += 1;
        }
        col += width;
        index += unit.byte_len;
    }
    WalkResult {
        end_row: row,
        end_col: col,
    }
}

/// Returns the cursor column on the final wrapped row of a line.
#[must_use]
pub fn next_cursor_col_for_line(line: &[u8], cols: u16) -> u16 {
    if cols == 0 {
        return 1;
    }
    walk_text(1, 1, line, cols).end_col.min(u32::from(cols)) as u16
}

/// Returns the byte offset of visual row `skip_rows + 1`.
#[must_use]
pub fn skip_visual_rows_in_line(text: &[u8], cols: u16, skip_rows: u16) -> usize {
    if skip_rows == 0 || cols == 0 || text.is_empty() {
        return 0;
    }

    let mut col = 1_u32;
    let mut rows_skipped = 0_u32;
    let mut units = ByteUnitCursor::new(text);
    let mut index = 0;
    while index < text.len() {
        let byte = text[index];
        if byte == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        match byte {
            b'\r' => {
                col = 1;
                index += 1;
                continue;
            }
            b'\n' => {
                col = 1;
                rows_skipped += 1;
                index += 1;
                if rows_skipped >= u32::from(skip_rows) {
                    return index;
                }
                continue;
            }
            b'\t' => {
                col = next_tab_stop_column(col, cols);
                index += 1;
                continue;
            }
            byte if byte < 32 => {
                index += 1;
                continue;
            }
            _ => {}
        }

        let unit = units.unit_at(index);
        if unit.cell_width == 0 {
            index += unit.byte_len;
            continue;
        }
        let width = u32::try_from(unit.cell_width).expect("display unit width fits u32");
        if should_wrap_at(col, width, cols) {
            col = 1;
            rows_skipped += 1;
            if rows_skipped >= u32::from(skip_rows) {
                return index;
            }
        }
        col += width;
        index += unit.byte_len;
    }
    text.len()
}

/// Counts visual rows containing content, including hard newlines and wraps.
#[must_use]
pub fn visual_rows_for_line(text: &[u8], cols: u16) -> u16 {
    if cols == 0 || text.is_empty() {
        return 1;
    }

    let mut col = 1_u32;
    let mut rows = 1_u32;
    let mut rows_with_content = 0_u32;
    let mut wrote_on_current_row = false;
    let mut units = ByteUnitCursor::new(text);
    let mut index = 0;
    while index < text.len() {
        let byte = text[index];
        if byte == 0x1b {
            index = ansi_sequence_end(text, index);
            continue;
        }
        match byte {
            b'\r' => {
                col = 1;
                index += 1;
                continue;
            }
            b'\n' => {
                if wrote_on_current_row {
                    rows_with_content = rows;
                }
                col = 1;
                rows += 1;
                wrote_on_current_row = false;
                index += 1;
                continue;
            }
            b'\t' => {
                col = next_tab_stop_column(col, cols);
                index += 1;
                continue;
            }
            byte if byte < 32 => {
                index += 1;
                continue;
            }
            _ => {}
        }

        let unit = units.unit_at(index);
        index += unit.byte_len;
        if unit.cell_width == 0 {
            continue;
        }
        let width = u32::try_from(unit.cell_width).expect("display unit width fits u32");
        if should_wrap_at(col, width, cols) {
            col = 1;
            rows += 1;
        }
        col += width;
        wrote_on_current_row = true;
    }

    if wrote_on_current_row {
        rows_with_content = rows;
    }
    u16::try_from(if rows_with_content == 0 { 1 } else { rows_with_content }).expect("visual rows fit u16")
}

fn should_wrap_at(col: u32, width: u32, cols: u16) -> bool {
    col + width - 1 > u32::from(cols)
}

fn next_tab_stop_column(col: u32, cols: u16) -> u32 {
    let columns = u32::from(cols);
    if col >= columns {
        return columns;
    }
    let zero_based = col - 1;
    ((zero_based / 8 + 1) * 8 + 1).min(columns)
}

/// Where the escape sequence starting at `start` ends, or `start` when no
/// escape starts there.
///
/// This walks bytes rather than text because the callers scan rows a byte at a
/// time and may stand inside a character. A sequence the row cuts short runs
/// to the end of the row, so a caller never emits half of one.
pub(crate) fn ansi_sequence_end(text: &[u8], start: usize) -> usize {
    if text.get(start) != Some(&0x1b) {
        return start;
    }
    let Some(kind) = text.get(start + 1) else {
        return text.len();
    };
    match kind {
        b'[' => text[start + 2..]
            .iter()
            .position(|byte| (b'@'..=b'~').contains(byte))
            .map_or(text.len(), |offset| start + 2 + offset + 1),
        b']' => {
            let mut index = start + 2;
            while index < text.len() {
                if text[index] == 0x07 {
                    return index + 1;
                }
                if text[index] == 0x1b && text.get(index + 1) == Some(&b'\\') {
                    return index + 2;
                }
                index += 1;
            }
            text.len()
        }
        _ => (start + 2).min(text.len()),
    }
}

#[cfg(test)]
mod tests;
