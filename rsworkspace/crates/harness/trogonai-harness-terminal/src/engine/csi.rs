//! What a completed `\x1b[…` sequence does to the grid.

use crate::render::CursorShape;

use super::cell::Cell;
use super::color::Color;
use super::parser::{FeedError, append_reply};
use super::reply::FeedSink;
use super::saved::{SavedCursor, SavedScreen};
use super::style::Style;
use super::{Grid, clamp, clamp_sub, initial_tab_stops, repair_wide_cells};

/// An extended colour spec and how many parameters it took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExtendedColor {
    color: Color,
    consumed: usize,
}

impl Grid {
    /// Acts on a completed control sequence, named by its final byte.
    pub(super) fn dispatch_csi(&mut self, final_byte: u8, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        match final_byte {
            b'H' | b'f' => self.position_cursor(self.param(0, 1), self.param(1, 1)),
            b'A' => {
                self.cursor_row = clamp_sub(self.cursor_row, self.param(0, 1), self.cursor_top());
                self.pending_wrap = false;
            }
            b'B' => {
                self.cursor_row = clamp(
                    self.cursor_row.saturating_add(self.param(0, 1)),
                    self.cursor_top(),
                    self.cursor_bottom(),
                );
                self.pending_wrap = false;
            }
            b'C' => {
                self.cursor_col = clamp(self.cursor_col.saturating_add(self.param(0, 1)), 1, self.cols);
                self.pending_wrap = false;
            }
            b'D' => {
                self.cursor_col = clamp_sub(self.cursor_col, self.param(0, 1), 1);
                self.pending_wrap = false;
            }
            b'E' => {
                self.cursor_row = clamp(
                    self.cursor_row.saturating_add(self.param(0, 1)),
                    self.cursor_top(),
                    self.cursor_bottom(),
                );
                self.cursor_col = 1;
                self.pending_wrap = false;
            }
            b'F' => {
                self.cursor_row = clamp_sub(self.cursor_row, self.param(0, 1), self.cursor_top());
                self.cursor_col = 1;
                self.pending_wrap = false;
            }
            b'G' | b'`' => {
                self.cursor_col = clamp(self.param(0, 1), 1, self.cols);
                self.pending_wrap = false;
            }
            b'd' => {
                self.cursor_row = clamp(self.param(0, 1), 1, self.rows);
                self.pending_wrap = false;
            }
            b'a' => {
                self.cursor_col = clamp(self.cursor_col.saturating_add(self.param(0, 1)), 1, self.cols);
                self.pending_wrap = false;
            }
            b'e' => {
                self.cursor_row = clamp(
                    self.cursor_row.saturating_add(self.param(0, 1)),
                    self.cursor_top(),
                    self.cursor_bottom(),
                );
                self.pending_wrap = false;
            }
            b'J' => self.erase_display(self.param_raw(0, 0), sink),
            b'K' => self.erase_line(self.param_raw(0, 0), sink),
            b'@' => self.insert_cells(self.param(0, 1), sink),
            b'P' => self.delete_cells(self.param(0, 1), sink),
            b'X' => self.erase_cells(self.param(0, 1), sink),
            b'L' => self.insert_lines(self.param(0, 1), sink),
            b'M' => self.delete_lines(self.param(0, 1), sink),
            b'S' => self.scroll_up(self.scroll_top, self.scroll_bottom, self.param(0, 1), sink),
            b'T' => self.scroll_down(self.scroll_top, self.scroll_bottom, self.param(0, 1), sink),
            b'I' => self.move_tabs_forward(self.param(0, 1)),
            b'Z' => self.move_tabs_backward(self.param(0, 1)),
            b'g' => self.clear_tab_stops(self.param_raw(0, 0)),
            b'm' => {
                if self.csi_private == 0 {
                    self.apply_sgr();
                }
            }
            b'h' | b'l' => self.dec_set_reset(final_byte == b'h'),
            b'n' => self.device_status_report(sink)?,
            b'c' => self.device_attributes(sink)?,
            b'r' => self.set_scroll_region(),
            b's' => self.save_cursor(),
            b'u' => {
                if self.csi_private == 0 {
                    self.restore_cursor();
                } else {
                    self.keyboard_protocol = self.csi_private != b'<' && self.param_raw(0, 0) != 0;
                }
            }
            b't' => self.window_query(sink)?,
            b'q' if self.csi_intermediate_count == 1 && self.csi_intermediates[0] == b' ' => {
                self.set_cursor_style(self.param_raw(0, 0));
            }
            _ => {}
        }
        Ok(())
    }

    /// The parameter at this position, with a default for one that is absent or
    /// written as an empty field.
    fn param(&self, index: usize, default: u16) -> u16 {
        if index >= usize::from(self.csi_param_count) {
            return default;
        }
        let value = self.csi_params[index];
        if value == 0 && !self.csi_has_digit && index + 1 == usize::from(self.csi_param_count) {
            return default;
        }
        if value == 0 { default } else { value }
    }

    /// The parameter at this position exactly as written, where zero is a value
    /// rather than an absence.
    fn param_raw(&self, index: usize, default: u16) -> u16 {
        if index >= usize::from(self.csi_param_count) {
            return default;
        }
        self.csi_params[index]
    }

    /// The topmost row the cursor may be moved to.
    const fn cursor_top(&self) -> u16 {
        if self.origin_mode { self.scroll_top } else { 1 }
    }

    /// The bottommost row the cursor may be moved to.
    const fn cursor_bottom(&self) -> u16 {
        if self.origin_mode {
            self.scroll_bottom
        } else {
            self.rows
        }
    }

    /// Puts the cursor at this one-indexed position, read relative to the
    /// scrolling region under origin mode.
    fn position_cursor(&mut self, row: u16, col: u16) {
        let top = self.cursor_top();
        let bottom = self.cursor_bottom();
        let absolute_row = if self.origin_mode {
            top.saturating_add(row.saturating_sub(1))
        } else {
            row
        };
        self.cursor_row = clamp(absolute_row, top, bottom);
        self.cursor_col = clamp(col, 1, self.cols);
        self.pending_wrap = false;
    }

    /// Remembers where the cursor is and what it is drawing with.
    pub(super) fn save_cursor(&mut self) {
        self.saved_cursor = Some(SavedCursor {
            row: self.cursor_row,
            col: self.cursor_col,
            pending_wrap: self.pending_wrap,
            style: self.current_style,
            origin_mode: self.origin_mode,
        });
    }

    /// Puts the cursor back where it was remembered, if it ever was.
    pub(super) fn restore_cursor(&mut self) {
        let Some(saved) = self.saved_cursor else {
            return;
        };
        self.cursor_row = clamp(saved.row, 1, self.rows);
        self.cursor_col = clamp(saved.col, 1, self.cols);
        self.pending_wrap = saved.pending_wrap;
        self.current_style = saved.style;
        self.origin_mode = saved.origin_mode;
    }

    /// Sets the band of rows that scrolls, and homes the cursor inside it.
    fn set_scroll_region(&mut self) {
        if self.csi_private != 0 {
            return;
        }
        let top = clamp(self.param(0, 1), 1, self.rows);
        let bottom = clamp(self.param(1, self.rows), 1, self.rows);
        if top >= bottom {
            return;
        }
        self.scroll_top = top;
        self.scroll_bottom = bottom;
        self.position_cursor(1, 1);
    }

    /// Opens blank cells at the cursor, pushing the rest of the row right.
    pub(super) fn insert_cells(&mut self, requested: u16, sink: &mut FeedSink<'_>) {
        let count = requested.min(self.cols - self.cursor_col + 1);
        if count == 0 {
            return;
        }
        sink.mark_touched_row(self.cursor_row);
        let base = self.row_base(self.cursor_row);
        let start = base + usize::from(self.cursor_col) - 1;
        let end = base + usize::from(self.cols);
        let blank = self.blank_cell();
        self.cells
            .copy_within(start..end - usize::from(count), start + usize::from(count));
        self.cells[start..start + usize::from(count)].fill(blank);
        repair_wide_cells(&mut self.cells[base..end], self.cols, 1);
        self.pending_wrap = false;
        self.last_printable_idx = None;
    }

    /// Removes cells at the cursor, pulling the rest of the row left.
    fn delete_cells(&mut self, requested: u16, sink: &mut FeedSink<'_>) {
        let count = requested.min(self.cols - self.cursor_col + 1);
        if count == 0 {
            return;
        }
        sink.mark_touched_row(self.cursor_row);
        let base = self.row_base(self.cursor_row);
        let start = base + usize::from(self.cursor_col) - 1;
        let end = base + usize::from(self.cols);
        let blank = self.blank_cell();
        self.cells.copy_within(start + usize::from(count)..end, start);
        self.cells[end - usize::from(count)..end].fill(blank);
        repair_wide_cells(&mut self.cells[base..end], self.cols, 1);
        self.pending_wrap = false;
        self.last_printable_idx = None;
    }

    /// Blanks cells at the cursor without moving anything.
    fn erase_cells(&mut self, requested: u16, sink: &mut FeedSink<'_>) {
        let count = requested.min(self.cols - self.cursor_col + 1);
        if count == 0 {
            return;
        }
        let start = (usize::from(self.cursor_row) - 1) * usize::from(self.cols) + usize::from(self.cursor_col) - 1;
        self.erase_range(start, start + usize::from(count));
        sink.mark_touched_row(self.cursor_row);
        self.pending_wrap = false;
        self.last_printable_idx = None;
    }

    /// Opens blank rows at the cursor, pushing the rest of the region down.
    fn insert_lines(&mut self, requested: u16, sink: &mut FeedSink<'_>) {
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        self.scroll_down(self.cursor_row, self.scroll_bottom, requested, sink);
        self.pending_wrap = false;
        self.last_printable_idx = None;
    }

    /// Removes rows at the cursor, pulling the rest of the region up.
    fn delete_lines(&mut self, requested: u16, sink: &mut FeedSink<'_>) {
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        self.scroll_up(self.cursor_row, self.scroll_bottom, requested, sink);
        self.pending_wrap = false;
        self.last_printable_idx = None;
    }

    /// Moves the cursor right to the next tab stops, stopping at the margin.
    pub(super) fn move_tabs_forward(&mut self, requested: u16) {
        for _ in 0..requested {
            let mut column = self.cursor_col.saturating_add(1);
            while column < self.cols && !self.tab_stops[usize::from(column) - 1] {
                column += 1;
            }
            self.cursor_col = column.min(self.cols);
        }
        self.pending_wrap = false;
    }

    /// Moves the cursor left to earlier tab stops, stopping at column one.
    fn move_tabs_backward(&mut self, requested: u16) {
        for _ in 0..requested {
            if self.cursor_col <= 1 {
                break;
            }
            let mut column = self.cursor_col - 1;
            while column > 1 && !self.tab_stops[usize::from(column) - 1] {
                column -= 1;
            }
            self.cursor_col = column;
        }
        self.pending_wrap = false;
    }

    /// Clears the tab stop under the cursor, or every one of them.
    fn clear_tab_stops(&mut self, mode: u16) {
        match mode {
            0 => self.tab_stops[usize::from(self.cursor_col) - 1] = false,
            3 => self.tab_stops.fill(false),
            _ => {}
        }
    }

    /// Answers a status query with the cursor position, or with "ready".
    fn device_status_report(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        let report = self.param_raw(0, 0);
        if report == 5 && self.csi_private == 0 {
            return append_reply(sink, "\x1b[0n".to_owned());
        }
        if report != 6 {
            return Ok(());
        }
        let row = if self.origin_mode {
            self.cursor_row.saturating_sub(self.scroll_top) + 1
        } else {
            self.cursor_row
        };
        let reply = if self.csi_private == b'?' {
            format!("\x1b[?{row};{}R", self.cursor_col)
        } else {
            format!("\x1b[{row};{}R", self.cursor_col)
        };
        append_reply(sink, reply)
    }

    /// Answers a device-attributes query with what this engine claims to be.
    fn device_attributes(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        if self.csi_private == b'>' {
            append_reply(sink, "\x1b[>0;0;0c".to_owned())
        } else if self.csi_private == 0 {
            append_reply(sink, "\x1b[?1;2c".to_owned())
        } else {
            Ok(())
        }
    }

    /// Answers the window queries a grid can answer, in cells rather than
    /// pixels, since it has no idea how large a cell is.
    fn window_query(&mut self, sink: &mut FeedSink<'_>) -> Result<(), FeedError> {
        let reply = match self.param_raw(0, 0) {
            14 => "\x1b[4;0;0t".to_owned(),
            16 => "\x1b[6;0;0t".to_owned(),
            18 => format!("\x1b[8;{};{}t", self.rows, self.cols),
            19 => format!("\x1b[9;{};{}t", self.rows, self.cols),
            _ => return Ok(()),
        };
        append_reply(sink, reply)
    }

    /// Sets the cursor's shape and whether it blinks, as DECSCUSR asks.
    fn set_cursor_style(&mut self, value: u16) {
        let (shape, blinking) = match value {
            0 | 1 => (CursorShape::Block, true),
            2 => (CursorShape::Block, false),
            3 => (CursorShape::Underline, true),
            4 => (CursorShape::Underline, false),
            5 => (CursorShape::Bar, true),
            6 => (CursorShape::Bar, false),
            _ => return,
        };
        self.cursor_shape = shape;
        self.cursor_blinking = blinking;
    }

    /// Applies the attributes and colours an SGR sequence asks for, ignoring
    /// codes this engine does not model.
    ///
    /// An empty parameter list is a full reset.
    fn apply_sgr(&mut self) {
        if self.csi_param_count == 0 {
            self.reset_sgr_presentation();
            return;
        }
        let mut index = 0;
        while index < usize::from(self.csi_param_count) {
            let parameter = self.csi_params[index];
            match parameter {
                0 => self.reset_sgr_presentation(),
                1 => self.current_style.flags.bold = true,
                2 => self.current_style.flags.dim = true,
                3 => self.current_style.flags.italic = true,
                4 => self.current_style.flags.underline = true,
                7 => self.current_style.flags.reverse = true,
                9 => self.current_style.flags.strike = true,
                22 => {
                    self.current_style.flags.bold = false;
                    self.current_style.flags.dim = false;
                }
                23 => self.current_style.flags.italic = false,
                24 => self.current_style.flags.underline = false,
                27 => self.current_style.flags.reverse = false,
                29 => self.current_style.flags.strike = false,
                30..=37 => {
                    self.current_style.fg = Color::Indexed(indexed_offset(parameter, 30));
                }
                38 => {
                    if let Some(extended) = self.extended_color_at(index) {
                        self.current_style.fg = extended.color;
                        index += extended.consumed;
                        continue;
                    }
                }
                39 => self.current_style.fg = Color::Default,
                40..=47 => {
                    self.current_style.bg = Color::Indexed(indexed_offset(parameter, 40));
                }
                48 => {
                    if let Some(extended) = self.extended_color_at(index) {
                        self.current_style.bg = extended.color;
                        index += extended.consumed;
                        continue;
                    }
                }
                49 => self.current_style.bg = Color::Default,
                90..=97 => {
                    self.current_style.fg = Color::Indexed(indexed_offset(parameter, 90) + 8);
                }
                100..=107 => {
                    self.current_style.bg = Color::Indexed(indexed_offset(parameter, 100) + 8);
                }
                _ => {}
            }
            index += 1;
        }
    }

    /// Drops every drawing attribute, keeping the active hyperlink, which is
    /// not one.
    fn reset_sgr_presentation(&mut self) {
        self.current_style = Style {
            hyperlink_id: self.current_style.hyperlink_id,
            ..Style::default()
        };
    }

    /// The colour the parameters after an SGR 38 or 48 introducer spell out.
    ///
    /// Reports `None` for a malformed spec, so the caller consumes only the
    /// introducer and reads the rest as ordinary parameters.
    fn extended_color_at(&self, index: usize) -> Option<ExtendedColor> {
        let count = usize::from(self.csi_param_count);
        if index + 1 >= count {
            return None;
        }
        match self.csi_params[index + 1] {
            5 => {
                if index + 2 >= count {
                    return None;
                }
                Some(ExtendedColor {
                    color: Color::Indexed(channel(self.csi_params[index + 2])),
                    consumed: 3,
                })
            }
            2 => {
                if index + 4 >= count {
                    return None;
                }
                Some(ExtendedColor {
                    color: Color::Rgb {
                        r: channel(self.csi_params[index + 2]),
                        g: channel(self.csi_params[index + 3]),
                        b: channel(self.csi_params[index + 4]),
                    },
                    consumed: 5,
                })
            }
            _ => None,
        }
    }

    /// Turns the modes a DECSET or DECRST sequence names on or off.
    fn dec_set_reset(&mut self, set: bool) {
        if self.csi_private == 0 {
            if self.csi_params[..usize::from(self.csi_param_count)].contains(&4) {
                self.insert_mode = set;
            }
            return;
        }
        if self.csi_private != b'?' {
            return;
        }
        for index in 0..usize::from(self.csi_param_count) {
            match self.csi_params[index] {
                1 => self.application_cursor_keys = set,
                6 => {
                    self.origin_mode = set;
                    self.position_cursor(1, 1);
                }
                7 => self.autowrap = set,
                25 => self.cursor_visible = set,
                47 | 1047 | 1049 => {
                    if set {
                        self.enter_alternate_screen();
                    } else {
                        self.leave_alternate_screen();
                    }
                }
                1000 => self.set_mouse_mode(0, set),
                1002 => self.set_mouse_mode(1, set),
                1003 => self.set_mouse_mode(2, set),
                1005 => self.set_mouse_mode(3, set),
                1006 => self.set_mouse_mode(4, set),
                1015 => self.set_mouse_mode(5, set),
                1004 => self.focus_tracking = set,
                2004 => self.bracketed_paste = set,
                2026 => self.sync_active = set,
                _ => {}
            }
        }
    }

    /// Turns one mouse reporting mode on or off.
    fn set_mouse_mode(&mut self, bit: u8, set: bool) {
        let mask = 1_u16 << bit;
        if set {
            self.mouse_modes |= mask;
        } else {
            self.mouse_modes &= !mask;
        }
    }

    /// Puts the grid back to how it started, keeping only its size.
    pub(super) fn reset_terminal(&mut self) {
        self.leave_alternate_screen();
        self.cells.fill(Cell::default());
        self.row_origin = 0;
        self.cursor_row = 1;
        self.cursor_col = 1;
        self.autowrap = true;
        self.pending_wrap = false;
        self.cursor_visible = true;
        self.cursor_shape = CursorShape::Block;
        self.cursor_blinking = true;
        self.scroll_top = 1;
        self.scroll_bottom = self.rows;
        self.origin_mode = false;
        self.insert_mode = false;
        self.bracketed_paste = false;
        self.mouse_modes = 0;
        self.focus_tracking = false;
        self.application_cursor_keys = false;
        self.application_keypad = false;
        self.keyboard_protocol = false;
        self.sync_active = false;
        self.sync_buffer.clear();
        self.current_style = Style::default();
        self.active_hyperlink_params.clear();
        self.hyperlink_pool.clear();
        self.hyperlink_pool_bytes = 0;
        self.next_hyperlink_compaction_at = super::hyperlink::HYPERLINK_COMPACT_INTERVAL;
        self.combining_suffix_pool.clear();
        self.combining_pool_bytes = 0;
        self.saved_cursor = None;
        self.last_printable_idx = None;
        self.utf8_len = 0;
        self.utf8_expected = 0;
        self.tab_stops = initial_tab_stops(self.cols);
        self.cancel_control_sequence();
    }

    /// Puts the normal screen aside and starts on a blank alternate one.
    fn enter_alternate_screen(&mut self) {
        if self.saved_normal_screen.is_some() {
            return;
        }
        let cell_count = self.cells.len();
        self.saved_normal_screen = Some(SavedScreen::capture(self));
        self.cells = vec![Cell::default(); cell_count];
        self.row_origin = 0;
        self.cursor_row = 1;
        self.cursor_col = 1;
        self.autowrap = true;
        self.pending_wrap = false;
        self.cursor_shape = CursorShape::Block;
        self.cursor_blinking = true;
        self.scroll_top = 1;
        self.scroll_bottom = self.rows;
        self.origin_mode = false;
        self.insert_mode = false;
        self.current_style = Style::default();
        self.active_hyperlink_params.clear();
        self.last_printable_idx = None;
        self.saved_cursor = None;
    }

    /// Puts the normal screen back, dropping the alternate one.
    fn leave_alternate_screen(&mut self) {
        let Some(saved) = self.saved_normal_screen.take() else {
            return;
        };
        saved.restore_to(self);
    }
}

/// The palette index an SGR colour code names, counted from its base code.
fn indexed_offset(parameter: u16, base: u16) -> u8 {
    u8::try_from(parameter - base).unwrap_or(u8::MAX)
}

/// One colour channel, which a parameter may overstate.
fn channel(value: u16) -> u8 {
    u8::try_from(value.min(255)).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests;
