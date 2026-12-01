//! Putting one display unit on the screen, and moving the screen under it.

use super::cell::Cell;
use super::parser::{FeedError, decode_utf8, display_unit_at_bytes};
use super::reply::FeedSink;
use super::style::Style;
use super::{Grid, LastColumnWrite};
use crate::limits::MAX_CELL_TEXT_BYTES;

use crate::engine::constants::JOIN_LOOKAHEAD_BYTES;

impl Grid {
    /// Writes one control byte or display unit, reporting how many source bytes
    /// it consumed.
    pub(super) fn write_byte(
        &mut self,
        bytes: &[u8],
        start: usize,
        sink: &mut FeedSink<'_>,
    ) -> Result<usize, FeedError> {
        let byte = bytes[start];
        match byte {
            b'\n' => {
                self.last_printable_idx = None;
                self.pending_wrap = false;
                self.cursor_col = 1;
                self.advance_row_or_scroll(sink);
                return Ok(1);
            }
            b'\r' => {
                self.last_printable_idx = None;
                self.pending_wrap = false;
                self.cursor_col = 1;
                return Ok(1);
            }
            0x08 => {
                self.last_printable_idx = None;
                self.pending_wrap = false;
                if self.cursor_col > 1 {
                    self.cursor_col -= 1;
                }
                return Ok(1);
            }
            b'\t' => {
                self.last_printable_idx = None;
                self.pending_wrap = false;
                self.move_tabs_forward(1);
                return Ok(1);
            }
            0x07 => {
                self.last_printable_idx = None;
                return Ok(1);
            }
            _ => {
                if byte < 0x20 {
                    self.last_printable_idx = None;
                    return Ok(1);
                }
            }
        }

        if let Some(joined) = self.join_last_printable(bytes, start, sink)? {
            return Ok(joined);
        }
        let unit = display_unit_at_bytes(bytes, start);
        let decoded = decode_utf8(bytes, start);
        let consumed = unit.byte_len;
        let width = u8::try_from(unit.cell_width).unwrap_or(u8::MAX);

        if width == 0 {
            if let Some(idx) = self.last_printable_idx {
                let marks =
                    core::str::from_utf8(&bytes[start..start + consumed]).expect("a zero-width display unit is text");
                self.append_combining_suffix(idx, marks)?;
            }
            return Ok(consumed);
        }
        self.last_printable_idx = None;

        if self.pending_wrap && self.autowrap {
            self.cursor_col = 1;
            self.advance_row_or_scroll(sink);
        }
        self.pending_wrap = false;

        if self.cursor_col + u16::from(width) - 1 > self.cols {
            if u16::from(width) > self.cols {
                return Ok(consumed);
            }
            if self.autowrap {
                self.cursor_col = 1;
                self.advance_row_or_scroll(sink);
            } else {
                self.cursor_col = self.cols - u16::from(width) + 1;
            }
        }

        if self.cursor_row >= 1 && self.cursor_row <= self.rows && self.cursor_col >= 1 && self.cursor_col <= self.cols
        {
            let last_column_write = (width == 1 && self.cursor_col == self.cols).then(|| LastColumnWrite {
                idx: self.cell_index(self.cursor_row, self.cursor_col),
                replaced: self.last_column_cells(self.cursor_row),
            });
            if self.insert_mode {
                self.insert_cells(u16::from(width), sink);
            }
            sink.mark_touched_row(self.cursor_row);
            let idx = self.cell_index(self.cursor_row, self.cursor_col);
            self.clear_wide_glyph_at(self.cursor_row, self.cursor_col);
            if width == 2 {
                self.clear_wide_glyph_at(self.cursor_row, self.cursor_col + 1);
            }
            self.cells[idx] = Cell {
                codepoint: decoded.codepoint,
                width,
                combining_suffix_id: 0,
                style: self.current_style,
            };
            if decoded.len < consumed {
                let marks = core::str::from_utf8(&bytes[start + decoded.len..start + consumed])
                    .expect("the tail of a display unit is text");
                self.append_combining_suffix(idx, marks)?;
            }
            self.last_printable_idx = Some(idx);
            self.last_column_write = last_column_write;
            if width == 2 && self.cursor_col < self.cols {
                self.cells[idx + 1] = Cell {
                    codepoint: '\0',
                    width: 0,
                    combining_suffix_id: 0,
                    style: self.current_style,
                };
            }
        }

        if self.cursor_col + u16::from(width) <= self.cols {
            self.cursor_col += u16::from(width);
        } else {
            // The cursor stops at the last column, and the wrap waits for the
            // next printable write.
            self.cursor_col = self.cols;
            if self.autowrap {
                self.pending_wrap = true;
            }
        }

        Ok(consumed)
    }

    fn last_column_cells(&self, row: u16) -> [Cell; 2] {
        let last = self.cells[self.cell_index(row, self.cols)];
        if self.cols == 1 {
            return [Cell::default(), last];
        }
        [self.cells[self.cell_index(row, self.cols - 1)], last]
    }

    /// Joins the bytes at `start` to the character written last when they
    /// continue it, as they do when a read ends inside an emoji, a keycap, or
    /// a flag, so its cell matches the one a single read would have written.
    /// Returns the bytes consumed, or `None` when they begin a new character.
    fn join_last_printable(
        &mut self,
        bytes: &[u8],
        start: usize,
        sink: &mut FeedSink<'_>,
    ) -> Result<Option<usize>, FeedError> {
        // Within one read, the character already took every byte it could.
        // An ASCII byte never continues one.
        if bytes[start] < 0x80 {
            return Ok(None);
        }
        let Some(idx) = self.last_printable_idx else {
            return Ok(None);
        };
        let cell = self.cells[idx];
        let mut joined = [0_u8; 4 + MAX_CELL_TEXT_BYTES + JOIN_LOOKAHEAD_BYTES];
        let mut known = cell.codepoint.encode_utf8(&mut joined).len();
        if let Some(suffix) = self.combining_suffix(cell.combining_suffix_id) {
            joined[known..known + suffix.len()].copy_from_slice(suffix.as_bytes());
            known += suffix.len();
        }
        let lookahead = &bytes[start..bytes.len().min(start + JOIN_LOOKAHEAD_BYTES)];
        joined[known..known + lookahead.len()].copy_from_slice(lookahead);
        let unit = display_unit_at_bytes(&joined[..known + lookahead.len()], 0);
        if unit.byte_len <= known {
            return Ok(None);
        }
        let added = core::str::from_utf8(&joined[known..unit.byte_len])
            .expect("the bytes that continue a display unit are text");
        if unit.cell_width <= usize::from(cell.width) {
            self.append_combining_suffix(idx, added)?;
        } else {
            self.widen_last_printable(idx, &joined[..unit.byte_len], added, sink)?;
        }
        Ok(Some(added.len()))
    }

    /// Widens the one-cell character at `idx` into the two-cell `unit`, whose
    /// last bytes are `added`, writing what a single read would have written.
    fn widen_last_printable(
        &mut self,
        idx: usize,
        unit: &[u8],
        added: &str,
        sink: &mut FeedSink<'_>,
    ) -> Result<(), FeedError> {
        if let Some(write) = self.current_last_column_write() {
            // A single read would have wrapped the wider character, or moved
            // it left without autowrap, and left the last columns as they were.
            if self.cell_index(self.cursor_row, self.cols) != idx {
                return self.append_combining_suffix(idx, added);
            }
            if self.cols > 1 {
                let before = self.cell_index(self.cursor_row, self.cols - 1);
                self.cells[before] = write.replaced[0];
            }
            self.cells[idx] = write.replaced[1];
            self.last_printable_idx = None;
            self.last_column_write = None;
            self.pending_wrap = false;
            self.write_byte(unit, 0, sink)?;
            return Ok(());
        }
        if self.cursor_col < 2 || self.cell_index(self.cursor_row, self.cursor_col - 1) != idx {
            return self.append_combining_suffix(idx, added);
        }
        let col = self.cursor_col - 1;
        if self.insert_mode {
            self.insert_cells(1, sink);
        }
        sink.mark_touched_row(self.cursor_row);
        self.clear_wide_glyph_at(self.cursor_row, col + 1);
        self.cells[idx].width = 2;
        self.append_combining_suffix(idx, added)?;
        self.last_printable_idx = Some(idx);
        self.cells[idx + 1] = Cell {
            codepoint: '\0',
            width: 0,
            combining_suffix_id: 0,
            style: self.cells[idx].style,
        };
        if col + 2 <= self.cols {
            self.cursor_col = col + 2;
        } else {
            self.cursor_col = self.cols;
            if self.autowrap {
                self.pending_wrap = true;
            }
        }
        Ok(())
    }

    /// Moves down one row, scrolling instead when the cursor is already at the
    /// bottom of the scrolling region.
    pub(super) fn advance_row_or_scroll(&mut self, sink: &mut FeedSink<'_>) {
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(self.scroll_top, self.scroll_bottom, 1, sink);
            return;
        }
        if self.cursor_row < self.rows {
            self.cursor_row += 1;
        }
    }

    /// Moves up one row, scrolling instead when the cursor is already at the
    /// top of the scrolling region.
    pub(super) fn reverse_index(&mut self, sink: &mut FeedSink<'_>) {
        if self.cursor_row == self.scroll_top {
            self.scroll_down(self.scroll_top, self.scroll_bottom, 1, sink);
        } else if self.cursor_row > 1 {
            self.cursor_row -= 1;
        }
    }

    /// Scrolls the region up, blanking the rows that come in at the bottom.
    pub(super) fn scroll_up(&mut self, top: u16, bottom: u16, requested: u16, sink: &mut FeedSink<'_>) {
        if top == 0 || bottom < top || bottom > self.rows {
            return;
        }
        let count = requested.min(bottom - top + 1);
        if count == 0 {
            return;
        }
        sink.stats.scrolled = true;
        sink.stats.scroll_rows = sink.stats.scroll_rows.saturating_add(count);
        sink.stats.touch_row(bottom);

        let blank = self.blank_cell();
        let cols = usize::from(self.cols);
        if top == 1 && bottom == self.rows && count == 1 {
            // The whole screen moving by one row is the common case, and it is
            // a rotation of the origin rather than a copy of every cell.
            self.row_origin += 1;
            if self.row_origin == self.rows {
                self.row_origin = 0;
            }
            let last_base = self.row_base(self.rows);
            self.cells[last_base..last_base + cols].fill(blank);
            return;
        }
        let mut row = top;
        while row + count <= bottom {
            let destination = self.row_base(row);
            let source = self.row_base(row + count);
            self.cells.copy_within(source..source + cols, destination);
            row += 1;
        }
        while row <= bottom {
            let base = self.row_base(row);
            self.cells[base..base + cols].fill(blank);
            row += 1;
        }
    }

    /// Scrolls the region down, blanking the rows that come in at the top.
    pub(super) fn scroll_down(&mut self, top: u16, bottom: u16, requested: u16, sink: &mut FeedSink<'_>) {
        if top == 0 || bottom < top || bottom > self.rows {
            return;
        }
        let count = requested.min(bottom - top + 1);
        if count == 0 {
            return;
        }
        sink.mark_touched_rows(top, bottom);

        let blank = self.blank_cell();
        let cols = usize::from(self.cols);
        let mut row = bottom;
        while row >= top + count {
            let destination = self.row_base(row);
            let source = self.row_base(row - count);
            self.cells.copy_within(source..source + cols, destination);
            row -= 1;
        }
        for clear_row in top..top + count {
            let base = self.row_base(clear_row);
            self.cells[base..base + cols].fill(blank);
        }
    }

    /// A blank cell in the background the grid is currently painting with.
    pub(super) fn blank_cell(&self) -> Cell {
        Cell {
            codepoint: ' ',
            width: 1,
            combining_suffix_id: 0,
            style: Style {
                bg: self.current_style.bg,
                ..Style::default()
            },
        }
    }

    /// Blanks both halves of any wide glyph covering this position, so no half
    /// is ever left without the other.
    pub(super) fn clear_wide_glyph_at(&mut self, row: u16, col: u16) {
        if row == 0 || row > self.rows || col == 0 || col > self.cols {
            return;
        }
        let idx = self.cell_index(row, col);
        let blank = self.blank_cell();
        match self.cells[idx].width {
            0 => {
                if col > 1 && self.cells[idx - 1].width == 2 {
                    self.cells[idx - 1] = blank;
                }
                self.cells[idx] = blank;
            }
            2 => {
                self.cells[idx] = blank;
                if col < self.cols && self.cells[idx + 1].width == 0 {
                    self.cells[idx + 1] = blank;
                }
            }
            _ => {}
        }
    }

    /// Blanks a run of cells counted in reading order, widened at either end so
    /// it never cuts a wide glyph in half.
    pub(super) fn erase_range(&mut self, start: usize, end: usize) {
        debug_assert!(start <= end && end <= self.cells.len());
        let cols = usize::from(self.cols);
        let mut expanded_start = start;
        let mut expanded_end = end;
        if expanded_start < expanded_end
            && !expanded_start.is_multiple_of(cols)
            && self.cells[self.physical_index_for_logical_offset(expanded_start)].width == 0
        {
            expanded_start -= 1;
        }
        if expanded_end > expanded_start
            && expanded_end < self.cells.len()
            && !expanded_end.is_multiple_of(cols)
            && self.cells[self.physical_index_for_logical_offset(expanded_end - 1)].width == 2
        {
            expanded_end += 1;
        }
        let blank = self.blank_cell();
        let mut logical = expanded_start;
        while logical < expanded_end {
            let col = logical % cols;
            let chunk_len = (cols - col).min(expanded_end - logical);
            let physical = self.physical_index_for_logical_offset(logical);
            self.cells[physical..physical + chunk_len].fill(blank);
            logical += chunk_len;
        }
    }

    /// Erases part or all of the screen, as ED asks.
    pub(super) fn erase_display(&mut self, mode: u16, sink: &mut FeedSink<'_>) {
        let total = usize::from(self.rows) * usize::from(self.cols);
        let cols = usize::from(self.cols);
        match mode {
            0 => {
                sink.mark_touched_rows(self.cursor_row, self.rows);
                let start = (usize::from(self.cursor_row) - 1) * cols + (usize::from(self.cursor_col) - 1);
                self.erase_range(start, total);
            }
            1 => {
                sink.mark_touched_rows(1, self.cursor_row);
                let end = (usize::from(self.cursor_row) - 1) * cols + usize::from(self.cursor_col);
                self.erase_range(0, end);
            }
            2 => {
                sink.mark_touched_rows(1, self.rows);
                self.erase_range(0, total);
            }
            // ED 3 clears scrollback, and this engine models none.
            _ => {}
        }
    }

    /// Erases part or all of the cursor's row, as EL asks.
    pub(super) fn erase_line(&mut self, mode: u16, sink: &mut FeedSink<'_>) {
        let cols = usize::from(self.cols);
        let row_base = (usize::from(self.cursor_row) - 1) * cols;
        match mode {
            0 => {
                sink.mark_touched_row(self.cursor_row);
                let start = row_base + usize::from(self.cursor_col) - 1;
                self.erase_range(start, row_base + cols);
            }
            1 => {
                sink.mark_touched_row(self.cursor_row);
                self.erase_range(row_base, row_base + usize::from(self.cursor_col));
            }
            2 => {
                sink.mark_touched_row(self.cursor_row);
                self.erase_range(row_base, row_base + cols);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
