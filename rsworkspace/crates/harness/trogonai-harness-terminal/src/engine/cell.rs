//! One position on the grid.

use super::style::Style;

/// One cell of the grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    /// Unicode codepoint in this cell. `'\0'` for the trailing half of a wide
    /// (double-width) cell so callers can tell single from wide.
    pub codepoint: char,
    /// How many columns this cell occupies: 1 for an ordinary cell, 2 for the
    /// lead half of a wide glyph, 0 for its trailing half.
    pub width: u8,
    /// Index into `Grid`'s combining-suffix pool. `0` means the lead
    /// codepoint has no remaining display-unit UTF-8 bytes.
    pub combining_suffix_id: u32,
    /// Style applied to this cell. Blank cells from erasures inherit the
    /// current background so `\x1b[48;5;236m\x1b[K` clears into the
    /// configured background, matching real terminals.
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            codepoint: ' ',
            width: 1,
            combining_suffix_id: 0,
            style: Style::default(),
        }
    }
}

/// Whether a cell carries no visible text, regardless of its style.
#[must_use]
pub fn is_blank_cell(cell: Cell) -> bool {
    cell.width == 1 && cell.codepoint == ' ' && cell.combining_suffix_id == 0
}
