//! The screen state DECSET 1049 puts aside, and the cursor DECSC does.

use crate::render::CursorShape;

use super::Grid;
use super::cell::Cell;
use super::style::Style;

/// What DECSC (`\x1b7`) remembers, restored by DECRC (`\x1b8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedCursor {
    /// Logical row, one-indexed.
    pub row: u16,
    /// Logical column, one-indexed.
    pub col: u16,
    /// Whether the cursor was sitting on a filled last column.
    pub pending_wrap: bool,
    /// The SGR state in force when the cursor was saved.
    pub style: Style,
    /// Whether rows were numbered from the scrolling region.
    pub origin_mode: bool,
}

/// The normal screen, put aside while the alternate screen is in use.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedScreen {
    /// How many rows the screen had.
    pub rows: u16,
    /// How many columns it had.
    pub cols: u16,
    /// Its cells, in physical order.
    pub cells: Vec<Cell>,
    /// Which physical row was showing as logical row one.
    pub row_origin: u16,
    /// Where the cursor was, one-indexed.
    pub cursor_row: u16,
    /// Where the cursor was, one-indexed.
    pub cursor_col: u16,
    /// Whether text wrapped at the right edge.
    pub autowrap: bool,
    /// Whether the cursor was sitting on a filled last column.
    pub pending_wrap: bool,
    /// Whether the cursor was drawn.
    pub cursor_visible: bool,
    /// What the cursor looked like.
    pub cursor_shape: CursorShape,
    /// Whether the cursor blinked.
    pub cursor_blinking: bool,
    /// The SGR state in force.
    pub current_style: Style,
    /// The exact OSC 8 parameter bytes of the open hyperlink, if any.
    pub active_hyperlink_params: Vec<u8>,
    /// The offset of the lead cell the last printable byte landed on.
    pub last_printable_idx: Option<usize>,
    /// Top of the scrolling region, one-indexed.
    pub scroll_top: u16,
    /// Bottom of the scrolling region, one-indexed.
    pub scroll_bottom: u16,
    /// Whether rows were numbered from the scrolling region.
    pub origin_mode: bool,
    /// Whether typing pushed what was there aside.
    pub insert_mode: bool,
    /// What DECSC had remembered on this screen.
    pub saved_cursor: Option<SavedCursor>,
}

impl SavedScreen {
    /// Takes the grid's live screen state, leaving the grid's own cells and
    /// hyperlink parameters empty for the caller to replace.
    pub(super) fn capture(grid: &mut Grid) -> Self {
        Self {
            rows: grid.rows,
            cols: grid.cols,
            cells: core::mem::take(&mut grid.cells),
            row_origin: grid.row_origin,
            cursor_row: grid.cursor_row,
            cursor_col: grid.cursor_col,
            autowrap: grid.autowrap,
            pending_wrap: grid.pending_wrap,
            cursor_visible: grid.cursor_visible,
            cursor_shape: grid.cursor_shape,
            cursor_blinking: grid.cursor_blinking,
            current_style: grid.current_style,
            active_hyperlink_params: core::mem::take(&mut grid.active_hyperlink_params),
            last_printable_idx: grid.last_printable_idx,
            scroll_top: grid.scroll_top,
            scroll_bottom: grid.scroll_bottom,
            origin_mode: grid.origin_mode,
            insert_mode: grid.insert_mode,
            saved_cursor: grid.saved_cursor,
        }
    }

    /// Hands the saved state back to the grid, dropping whatever the grid held.
    ///
    /// Every field returns except [`Self::cursor_visible`]: DECTCEM survives a
    /// 1049 switch in both directions, so whether the cursor is drawn is one
    /// fact about the terminal rather than one per screen.
    pub(super) fn restore_to(self, grid: &mut Grid) {
        grid.rows = self.rows;
        grid.cols = self.cols;
        grid.cells = self.cells;
        grid.row_origin = self.row_origin;
        grid.cursor_row = self.cursor_row;
        grid.cursor_col = self.cursor_col;
        grid.autowrap = self.autowrap;
        grid.pending_wrap = self.pending_wrap;
        grid.cursor_shape = self.cursor_shape;
        grid.cursor_blinking = self.cursor_blinking;
        grid.current_style = self.current_style;
        grid.active_hyperlink_params = self.active_hyperlink_params;
        grid.last_printable_idx = self.last_printable_idx;
        grid.last_column_write = None;
        grid.scroll_top = self.scroll_top;
        grid.scroll_bottom = self.scroll_bottom;
        grid.origin_mode = self.origin_mode;
        grid.insert_mode = self.insert_mode;
        grid.saved_cursor = self.saved_cursor;
    }
}
