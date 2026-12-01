//! Bounded text-terminal engine shared by live terminal sessions, recovery,
//! replay, and deterministic rendering tests.
//!
//! Graphical terminal protocols are deliberately outside this module's
//! contract: what a [`Grid`] models is a fixed rectangle of styled cells, a
//! cursor, and the modes a VT100-family sequence can put it in.

pub mod cell;
pub mod checkpoint;
pub mod color;
mod constants;
pub mod csi;
#[cfg(test)]
mod fixture;
pub mod hyperlink;
pub mod parser;
pub mod reply;
pub mod saved;
pub mod snapshot;
pub mod style;
pub mod write;

use crate::render::{CursorShape, MAX_RENDER_CELLS};

pub use cell::{Cell, is_blank_cell};
pub use color::Color;
pub use hyperlink::HyperlinkResource;
pub use parser::FeedError;
pub use reply::{FeedMode, FeedResult, FeedStats, ProtocolReply};
pub use saved::{SavedCursor, SavedScreen};
pub use style::{Style, StyleFlags};

pub(crate) use crate::engine::constants::{
    CHECKPOINT_LAST_COLUMN_REVISION, CHECKPOINT_LEGACY_REVISION, CHECKPOINT_MAGIC,
};
pub use crate::engine::constants::{
    CHECKPOINT_SCHEMA_REVISION, MAX_REPLY_EFFECT_BYTES, MAX_REPLY_EFFECT_TOTAL_BYTES, MAX_REPLY_EFFECTS,
};
use crate::engine::constants::{
    MAX_COMBINING_POOL_BYTES, MAX_CSI_INTERMEDIATES, MAX_CSI_PARAMS, MAX_HYPERLINK_POOL_BYTES, MAX_POOL_ENTRIES,
    MAX_STRING_BYTES, MAX_SYNC_BYTES,
};

/// Whether this build reads checkpoint payloads of this revision.
#[must_use]
pub const fn supports_checkpoint_revision(revision: u16) -> bool {
    revision >= CHECKPOINT_LEGACY_REVISION && revision <= CHECKPOINT_SCHEMA_REVISION
}

/// A grid that is not a grid: zero-sized, or larger than a screen may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a terminal grid is between one and {MAX_RENDER_CELLS} cells")]
pub struct InvalidGridSizeError;

/// The name [`InvalidGridSizeError`] had before every error type ended in `Error`.
pub type InvalidGridSize = InvalidGridSizeError;

/// Where the byte stream currently is in a control sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum State {
    /// Not inside one.
    #[default]
    Normal,
    /// After `\x1b`.
    Escape,
    /// After `\x1b[`.
    Csi,
    /// After `\x1b]`.
    Osc,
    /// After `\x1bP`.
    Dcs,
}

/// A bounded text terminal: a rectangle of styled cells and the modes a
/// VT100-family byte stream can put it in.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) cells: Vec<Cell>,
    /// Physical row backing logical terminal row one. Scrolling rotates this
    /// origin instead of shifting the complete cell grid.
    pub(crate) row_origin: u16,
    pub(crate) cursor_row: u16,
    pub(crate) cursor_col: u16,
    pub(crate) autowrap: bool,
    /// Lazy-wrap flag: set when the cursor fills the last column. The next
    /// printable write consumes the flag and wraps before writing. Any
    /// cursor-moving sequence clears it without wrapping.
    pub(crate) pending_wrap: bool,
    pub(crate) cursor_visible: bool,
    pub(crate) cursor_shape: CursorShape,
    pub(crate) cursor_blinking: bool,
    pub(crate) scroll_top: u16,
    pub(crate) scroll_bottom: u16,
    pub(crate) origin_mode: bool,
    pub(crate) insert_mode: bool,
    pub(crate) bracketed_paste: bool,
    pub(crate) mouse_modes: u16,
    pub(crate) focus_tracking: bool,
    pub(crate) application_cursor_keys: bool,
    pub(crate) application_keypad: bool,
    pub(crate) keyboard_protocol: bool,
    pub(crate) tab_stops: Vec<bool>,
    pub(crate) sync_active: bool,
    pub(crate) sync_buffer: Vec<u8>,
    /// Controls whether DEC-2026 blocks apply atomically or immediately.
    /// Shadow grids disable buffering so clones include in-block clears;
    /// otherwise DECRST could erase content omitted from the following diff.
    pub(crate) defer_sync_updates: bool,
    /// Active SGR state, applied to any cell the cursor writes into and to the
    /// background of cells cleared by EL or ED.
    pub(crate) current_style: Style,

    pub(crate) state: State,
    pub(crate) csi_params: [u16; MAX_CSI_PARAMS],
    pub(crate) csi_param_count: u8,
    pub(crate) csi_has_digit: bool,
    pub(crate) csi_private: u8,
    pub(crate) csi_intermediates: [u8; MAX_CSI_INTERMEDIATES],
    pub(crate) csi_intermediate_count: u8,
    pub(crate) osc_saw_esc: bool,
    /// Captured OSC payload bytes, retained to interpret OSC 8. Other OSC
    /// codes are still ignored.
    pub(crate) osc_buffer: Vec<u8>,
    pub(crate) dcs_saw_esc: bool,
    pub(crate) dcs_buffer: Vec<u8>,
    pub(crate) utf8_buffer: [u8; 4],
    pub(crate) utf8_len: u8,
    pub(crate) utf8_expected: u8,
    /// Links indexed by `Style::hyperlink_id`. Id `0` is the sentinel
    /// "no hyperlink" and is not stored here, so lookup is `id - 1`.
    pub(crate) hyperlink_pool: Vec<HyperlinkResource>,
    pub(crate) hyperlink_pool_bytes: usize,
    /// Pool size at which the next new link first drops unused ones. Only the
    /// scan cadence depends on it, never a link's identity.
    pub(crate) next_hyperlink_compaction_at: usize,
    /// Ordered UTF-8 suffixes indexed by `Cell::combining_suffix_id`. Ids are
    /// grid-local.
    pub(crate) combining_suffix_pool: Vec<String>,
    pub(crate) combining_pool_bytes: usize,
    /// Exact OSC 8 parameter bytes for the currently active hyperlink. Cell
    /// links keep their own copy after the active one closes.
    pub(crate) active_hyperlink_params: Vec<u8>,
    /// Normal screen put aside by DECSET 1049. While this is present, the
    /// grid's own fields are the alternate screen.
    pub(crate) saved_normal_screen: Option<SavedScreen>,
    pub(crate) saved_cursor: Option<SavedCursor>,
    /// Lead cell written by the most recent printable input byte sequence. A
    /// following zero-width codepoint modifies this cell.
    pub(crate) last_printable_idx: Option<usize>,
    /// What a one-cell character in the last column wrote over. Current only
    /// while `last_printable_idx` names that character.
    pub(crate) last_column_write: Option<LastColumnWrite>,
}

/// The cells a one-cell character in the last column wrote over. If a later
/// read widens the character to two cells, they are put back, so it wraps or
/// moves left as it would have had it arrived in one read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LastColumnWrite {
    /// The character's cell.
    pub(crate) idx: usize,
    /// The cells of the last two columns, or a blank and the only column.
    pub(crate) replaced: [Cell; 2],
}

impl Grid {
    /// A blank grid of this size, with tab stops every eight columns.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidGridSizeError`] for a zero dimension, or for a size with
    /// more cells than a render snapshot may carry.
    pub fn new(cols: u16, rows: u16) -> Result<Self, InvalidGridSizeError> {
        if cols == 0 || rows == 0 {
            return Err(InvalidGridSizeError);
        }
        let cell_count = usize::from(cols)
            .checked_mul(usize::from(rows))
            .ok_or(InvalidGridSizeError)?;
        if cell_count > MAX_RENDER_CELLS {
            return Err(InvalidGridSizeError);
        }
        Ok(Self {
            rows,
            cols,
            cells: vec![Cell::default(); cell_count],
            row_origin: 0,
            cursor_row: 1,
            cursor_col: 1,
            autowrap: true,
            pending_wrap: false,
            cursor_visible: true,
            cursor_shape: CursorShape::Block,
            cursor_blinking: true,
            scroll_top: 1,
            scroll_bottom: rows,
            origin_mode: false,
            insert_mode: false,
            bracketed_paste: false,
            mouse_modes: 0,
            focus_tracking: false,
            application_cursor_keys: false,
            application_keypad: false,
            keyboard_protocol: false,
            tab_stops: initial_tab_stops(cols),
            sync_active: false,
            sync_buffer: Vec::new(),
            defer_sync_updates: true,
            current_style: Style::default(),
            state: State::Normal,
            csi_params: [0; MAX_CSI_PARAMS],
            csi_param_count: 0,
            csi_has_digit: false,
            csi_private: 0,
            csi_intermediates: [0; MAX_CSI_INTERMEDIATES],
            csi_intermediate_count: 0,
            osc_saw_esc: false,
            osc_buffer: Vec::new(),
            dcs_saw_esc: false,
            dcs_buffer: Vec::new(),
            utf8_buffer: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            hyperlink_pool: Vec::new(),
            hyperlink_pool_bytes: 0,
            next_hyperlink_compaction_at: hyperlink::HYPERLINK_COMPACT_INTERVAL,
            combining_suffix_pool: Vec::new(),
            combining_pool_bytes: 0,
            active_hyperlink_params: Vec::new(),
            saved_normal_screen: None,
            saved_cursor: None,
            last_printable_idx: None,
            last_column_write: None,
        })
    }

    /// Builds a frame grid from validated cells and their resource pools.
    ///
    /// This is the materialization boundary used by renderers that own cells
    /// while composing a frame. Resource identifiers remain one-based.
    pub fn from_frame(
        cols: u16,
        rows: u16,
        cells: Vec<Cell>,
        hyperlinks: Vec<HyperlinkResource>,
        combining_suffixes: Vec<String>,
        cursor: Option<(u16, u16, bool)>,
    ) -> Result<Self, InvalidGridSizeError> {
        let mut grid = Self::new(cols, rows)?;
        if cells.len() != usize::from(cols) * usize::from(rows) {
            return Err(InvalidGridSizeError);
        }
        grid.cells = cells;
        grid.hyperlink_pool_bytes = hyperlinks.iter().map(HyperlinkResource::byte_len).sum();
        grid.hyperlink_pool = hyperlinks;
        grid.combining_pool_bytes = combining_suffixes.iter().map(String::len).sum();
        grid.combining_suffix_pool = combining_suffixes;
        if let Some((row, col, visible)) = cursor {
            if row == 0 || row > rows || col == 0 || col > cols {
                return Err(InvalidGridSizeError);
            }
            grid.cursor_row = row;
            grid.cursor_col = col;
            grid.cursor_visible = visible;
        }
        Ok(grid)
    }

    /// Enables or disables automatic wrapping for subsequent feeds.
    pub const fn set_autowrap(&mut self, enabled: bool) {
        self.autowrap = enabled;
    }

    /// Returns the current one-based cursor row.
    #[must_use]
    pub const fn cursor_row(&self) -> u16 {
        self.cursor_row
    }

    /// How many rows the grid has.
    #[must_use]
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    /// How many columns the grid has.
    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    /// Whether a DEC-2026 block is buffered rather than applied as it arrives.
    ///
    /// A shadow grid turns this off so a clone includes in-block clears;
    /// otherwise DECRST could erase content the following diff left out.
    pub const fn set_defer_sync_updates(&mut self, defer: bool) {
        self.defer_sync_updates = defer;
    }

    /// Resizes the grid, keeping top-left content, clipping anything outside
    /// the new bounds and filling any grown area with blanks.
    ///
    /// This is what a real terminal does when a pane changes size: content is
    /// not auto-cleared, so repainting is the caller's business.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidGridSizeError`] for a zero dimension, or for a size with
    /// more cells than a render snapshot may carry.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), InvalidGridSizeError> {
        if cols == 0 || rows == 0 {
            return Err(InvalidGridSizeError);
        }
        if cols == self.cols && rows == self.rows {
            return Ok(());
        }
        let cell_count = usize::from(cols)
            .checked_mul(usize::from(rows))
            .ok_or(InvalidGridSizeError)?;
        if cell_count > MAX_RENDER_CELLS {
            return Err(InvalidGridSizeError);
        }

        self.cells = resized_cells(&self.cells, self.cols, self.rows, self.row_origin, cols, rows);
        self.tab_stops = resized_tab_stops(&self.tab_stops, cols);
        self.cols = cols;
        self.rows = rows;
        self.row_origin = 0;
        self.cursor_row = self.cursor_row.min(rows);
        self.cursor_col = self.cursor_col.min(cols);
        self.last_printable_idx = None;
        self.scroll_top = 1;
        self.scroll_bottom = rows;
        self.origin_mode = false;

        if let Some(saved) = self.saved_normal_screen.as_mut() {
            saved.cells = resized_cells(&saved.cells, saved.cols, saved.rows, saved.row_origin, cols, rows);
            saved.rows = rows;
            saved.cols = cols;
            saved.row_origin = 0;
            saved.cursor_row = saved.cursor_row.min(rows);
            saved.cursor_col = saved.cursor_col.min(cols);
            saved.last_printable_idx = None;
            saved.scroll_top = 1;
            saved.scroll_bottom = rows;
            saved.origin_mode = false;
        }
        Ok(())
    }

    /// The offset the first cell of this one-indexed logical row lives at.
    pub(crate) fn row_base(&self, row: u16) -> usize {
        debug_assert!(row >= 1 && row <= self.rows);
        physical_row_index(self.row_origin, row - 1, self.rows) * usize::from(self.cols)
    }

    /// The offset this one-indexed logical position lives at.
    pub(crate) fn cell_index(&self, row: u16, col: u16) -> usize {
        debug_assert!(col >= 1 && col <= self.cols);
        self.row_base(row) + usize::from(col) - 1
    }

    /// Turns an offset counted in reading order into the offset it occupies
    /// once the scroll origin is taken into account.
    pub(crate) fn physical_index_for_logical_offset(&self, offset: usize) -> usize {
        debug_assert!(offset < self.cells.len());
        let cols = usize::from(self.cols);
        let logical_row = u16::try_from(offset / cols).unwrap_or(u16::MAX);
        let col = offset % cols;
        physical_row_index(self.row_origin, logical_row, self.rows) * cols + col
    }

    /// A copy of the cell at this one-indexed position, or `None` off the grid.
    #[must_use]
    pub fn cell_at(&self, row: u16, col: u16) -> Option<Cell> {
        if row < 1 || row > self.rows || col < 1 || col > self.cols {
            return None;
        }
        Some(self.cells[self.cell_index(row, col)])
    }
}

/// Tab stops every eight columns, which is where a terminal starts. Column one
/// is not one of them: a tab from the home position moves.
fn initial_tab_stops(cols: u16) -> Vec<bool> {
    (0..usize::from(cols)).map(|col| col != 0 && col % 8 == 0).collect()
}

/// The stops for a new width: the fresh eight-column default, overwritten by as
/// much of the old set as still fits.
fn resized_tab_stops(current: &[bool], cols: u16) -> Vec<bool> {
    let mut stops = initial_tab_stops(cols);
    let kept = stops.len().min(current.len());
    stops[..kept].copy_from_slice(&current[..kept]);
    stops
}

/// The cells of a grid this size, holding as much of the source's top-left as
/// fits, with any half of a wide glyph the clip cut in two blanked out.
fn resized_cells(
    source: &[Cell],
    source_cols: u16,
    source_rows: u16,
    source_row_origin: u16,
    cols: u16,
    rows: u16,
) -> Vec<Cell> {
    let mut cells = vec![Cell::default(); usize::from(cols) * usize::from(rows)];
    let copy_rows = source_rows.min(rows);
    let copy_cols = usize::from(source_cols.min(cols));
    for row in 0..copy_rows {
        let source_base = physical_row_index(source_row_origin, row, source_rows) * usize::from(source_cols);
        let destination_base = usize::from(row) * usize::from(cols);
        cells[destination_base..destination_base + copy_cols]
            .copy_from_slice(&source[source_base..source_base + copy_cols]);
    }
    repair_wide_cells(&mut cells, cols, rows);
    cells
}

/// Which physical row is showing as this logical one.
pub(crate) fn physical_row_index(origin: u16, logical_row: u16, rows: u16) -> usize {
    debug_assert!(rows > 0);
    debug_assert!(origin < rows);
    debug_assert!(logical_row < rows);
    let index = usize::from(origin) + usize::from(logical_row);
    if index < usize::from(rows) {
        index
    } else {
        index - usize::from(rows)
    }
}

/// Blanks every cell whose wide-glyph pairing did not survive whatever produced
/// this buffer, so no half of a wide glyph is ever left without its other half.
pub(crate) fn repair_wide_cells(cells: &mut [Cell], cols: u16, rows: u16) {
    for row in 0..usize::from(rows) {
        let row_base = row * usize::from(cols);
        for col in 0..usize::from(cols) {
            let idx = row_base + col;
            let broken = match cells[idx].width {
                0 => {
                    col == 0
                        || cells[idx].codepoint != '\0'
                        || cells[idx].combining_suffix_id != 0
                        || cells[idx - 1].width != 2
                        || cells[idx].style != cells[idx - 1].style
                }
                1 => false,
                2 => {
                    col + 1 >= usize::from(cols)
                        || cells[idx + 1].width != 0
                        || cells[idx + 1].codepoint != '\0'
                        || cells[idx + 1].combining_suffix_id != 0
                        || cells[idx + 1].style != cells[idx].style
                }
                _ => true,
            };
            if broken {
                cells[idx] = Cell::default();
            }
        }
    }
}

/// `value` held between the two bounds, answering the low one when they cross.
pub(crate) const fn clamp(value: u16, low: u16, high: u16) -> u16 {
    if high < low || value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}

/// `value` reduced by `sub`, never below `low` and never wrapping.
pub(crate) const fn clamp_sub(value: u16, sub: u16, low: u16) -> u16 {
    if sub >= value {
        return low;
    }
    let reduced = value - sub;
    if reduced < low { low } else { reduced }
}
