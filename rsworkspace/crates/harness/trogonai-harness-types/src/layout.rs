//! Where a terminal frame's rows sit.

use core::num::NonZeroU16;

use thiserror::Error;

/// A terminal too short to hold a frame.
///
/// Mirrors `error.TerminalTooSmallError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Error)]
#[error("TerminalTooSmallError")]
pub struct TerminalTooSmallError;

/// How big a terminal is, as a terminal that exists reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowSize {
    rows: NonZeroU16,
    cols: NonZeroU16,
}

impl WindowSize {
    /// A terminal of this size, or `None` for a terminal reporting no rows or
    /// no columns.
    #[must_use]
    pub const fn new(rows: u16, cols: u16) -> Option<Self> {
        match (NonZeroU16::new(rows), NonZeroU16::new(cols)) {
            (Some(rows), Some(cols)) => Some(Self { rows, cols }),
            _ => None,
        }
    }

    /// How many rows the terminal has.
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows.get()
    }

    /// How many columns the terminal has.
    #[must_use]
    pub const fn cols(self) -> u16 {
        self.cols.get()
    }

    /// The frame this terminal holds, with `footer_rows` kept for the footer.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalTooSmallError`] for a terminal too short to hold the
    /// frame; see [`Layout::from_size`].
    pub const fn layout(self, footer_rows: u16) -> Result<Layout, TerminalTooSmallError> {
        Layout::from_size(self.rows(), self.cols(), footer_rows)
    }
}

/// Which row of a terminal each part of a frame is drawn on.
///
/// Rows count from one, the way a terminal addresses them, so `hint_row` is
/// `rows` and not `rows - 1`. Construct one with [`Layout::from_size`]: the
/// derived rows only agree with each other for a terminal tall enough to hold
/// them, and that is the check `from_size` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Layout {
    rows: u16,
    cols: u16,
    content_bottom: u16,
    divider_top_row: u16,
    input_row: u16,
    divider_bottom_row: u16,
    hint_row: u16,
}

impl Layout {
    /// The rows a frame reserves for its own dividers, input line and hint.
    ///
    /// Named here because [`Layout::from_size`] has to test it (see the doc comment there).
    pub const FRAME_ROWS: u16 = 3;

    /// The frame a terminal of this size holds, with `footer_rows` kept for
    /// the footer.
    ///
    ///
    /// So the refusal is the taller of the two bounds.
    pub const fn from_size(rows: u16, cols: u16, footer_rows: u16) -> Result<Self, TerminalTooSmallError> {
        if rows <= footer_rows || rows < Self::FRAME_ROWS {
            return Err(TerminalTooSmallError);
        }
        Ok(Self {
            rows,
            cols,
            content_bottom: rows - footer_rows,
            divider_top_row: rows - 3,
            input_row: rows - 2,
            divider_bottom_row: rows - 1,
            hint_row: rows,
        })
    }

    /// Builds a layout from already-solved row geometry.
    ///
    /// Renderers use this after independently solving footer placement. The
    /// caller is responsible for keeping every row within `rows`.
    #[must_use]
    pub const fn from_geometry(
        rows: u16,
        cols: u16,
        content_bottom: u16,
        divider_top_row: u16,
        input_row: u16,
        divider_bottom_row: u16,
        hint_row: u16,
    ) -> Self {
        Self {
            rows,
            cols,
            content_bottom,
            divider_top_row,
            input_row,
            divider_bottom_row,
            hint_row,
        }
    }

    /// How many rows the terminal has.
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows
    }

    /// How many columns the terminal has.
    #[must_use]
    pub const fn cols(self) -> u16 {
        self.cols
    }

    /// The last row the transcript may draw on.
    #[must_use]
    pub const fn content_bottom(self) -> u16 {
        self.content_bottom
    }

    /// The divider above the input line.
    #[must_use]
    pub const fn divider_top_row(self) -> u16 {
        self.divider_top_row
    }

    /// The row the composer draws on.
    #[must_use]
    pub const fn input_row(self) -> u16 {
        self.input_row
    }

    /// The divider below the input line.
    #[must_use]
    pub const fn divider_bottom_row(self) -> u16 {
        self.divider_bottom_row
    }

    /// The last row of the terminal, where the hint draws.
    #[must_use]
    pub const fn hint_row(self) -> u16 {
        self.hint_row
    }
}

/// What a frame cost to draw.
///
/// They start at zero and only ever climb, so a saturating add is the whole contract: a frame
/// counter that wrapped would read as a frame nobody drew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Metrics {
    ansi_bytes: usize,
    full_redraws: usize,
    debounced_resizes: usize,
}

impl Metrics {
    /// Counts `bytes` more of escape sequences written.
    pub const fn add_ansi_bytes(&mut self, bytes: usize) {
        self.ansi_bytes = self.ansi_bytes.saturating_add(bytes);
    }

    /// Counts one more repaint of the whole screen.
    pub const fn add_full_redraw(&mut self) {
        self.full_redraws = self.full_redraws.saturating_add(1);
    }

    /// Counts one more resize geometry application admitted by the debounce lifecycle.
    pub const fn add_debounced_resize(&mut self) {
        self.debounced_resizes = self.debounced_resizes.saturating_add(1);
    }

    /// How many bytes of escape sequences have been written.
    #[must_use]
    pub const fn ansi_bytes(self) -> usize {
        self.ansi_bytes
    }

    /// How many times the whole screen has been repainted.
    #[must_use]
    pub const fn full_redraws(self) -> usize {
        self.full_redraws
    }

    /// How many resize geometry applications the debounce lifecycle admitted.
    #[must_use]
    pub const fn debounced_resizes(self) -> usize {
        self.debounced_resizes
    }
}

#[cfg(test)]
mod tests;
