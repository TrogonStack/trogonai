//! Turning a grid into something to look at: a render snapshot, plain text, or
//! the escape sequences that repaint one terminal into another.

use std::fmt::Write as _;

use crate::render::{
    CellColor, CellKind, CellStyle, Dimensions, InvalidRenderSnapshotError, RenderCell, RenderCursor, RenderSnapshot,
    TerminalModes,
};

use super::cell::{Cell, is_blank_cell};
use super::color::Color;
use super::parser::RestorePresentationFailedError;
use super::style::Style;
use super::{Grid, State};

/// Why a grid could not be projected as a screen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRenderCellError {
    /// A cell names a combining suffix this grid never interned.
    #[error("a cell names a combining suffix the grid does not hold")]
    UnknownCombiningSuffix,
    /// The projection is not a screen.
    #[error("{0}")]
    Snapshot(#[from] InvalidRenderSnapshotError),
}

/// The name [`InvalidRenderCellError`] had before every error type ended in `Error`.
pub type InvalidRenderCell = InvalidRenderCellError;

/// Which end of a cell a colour is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorChannel {
    /// The text.
    Foreground,
    /// What is behind it.
    Background,
}

impl Grid {
    /// An immutable projection of what the grid currently shows.
    ///
    /// # Errors
    ///
    /// [`InvalidRenderCellError`] when a cell names a combining suffix the grid does
    /// not hold, or when the projection is larger than a screen may be.
    pub fn render_snapshot(&self) -> Result<RenderSnapshot, InvalidRenderCellError> {
        let mut cells = Vec::with_capacity(self.cells.len());
        for row in 1..=self.rows {
            let base = self.row_base(row);
            for col in 0..usize::from(self.cols) {
                let cell = self.cells[base + col];
                let kind = match cell.width {
                    0 => CellKind::Continuation,
                    2 => CellKind::Wide,
                    _ if is_blank_cell(cell) => CellKind::Blank,
                    _ => CellKind::Single,
                };
                let mut text = String::new();
                if matches!(kind, CellKind::Single | CellKind::Wide) {
                    text.push(cell.codepoint);
                    match self.combining_suffix(cell.combining_suffix_id) {
                        Some(suffix) => text.push_str(suffix),
                        None if cell.combining_suffix_id != 0 => {
                            return Err(InvalidRenderCellError::UnknownCombiningSuffix);
                        }
                        None => {}
                    }
                }
                cells.push(RenderCell {
                    kind,
                    text,
                    style: render_style(cell.style),
                });
            }
        }
        let dimensions = Dimensions::new(self.rows, self.cols).map_err(InvalidRenderSnapshotError::from)?;
        let cursor = RenderCursor {
            row: self.cursor_row - 1,
            column: self.cursor_col - 1,
            visible: self.cursor_visible,
            shape: self.cursor_shape,
            blinking: self.cursor_blinking,
        };
        let modes = TerminalModes {
            alternate_screen: self.saved_normal_screen.is_some(),
            origin: self.origin_mode,
            autowrap: self.autowrap,
            insert: self.insert_mode,
            bracketed_paste: self.bracketed_paste,
            mouse_tracking: self.mouse_modes != 0,
            focus_tracking: self.focus_tracking,
            application_cursor_keys: self.application_cursor_keys,
            application_keypad: self.application_keypad,
            keyboard_protocol: self.keyboard_protocol,
            synchronized_updates: self.sync_active,
        };
        Ok(RenderSnapshot::new(dimensions, cursor, modes, cells)?)
    }

    /// Appends what one row reads as, attributes discarded and trailing blanks
    /// kept so a positional assertion stays stable.
    pub fn row_text(&self, row: u16, out: &mut String) {
        if row == 0 || row > self.rows {
            return;
        }
        let base = self.row_base(row);
        for col in 0..usize::from(self.cols) {
            let cell = self.cells[base + col];
            if cell.width == 0 {
                continue;
            }
            out.push(if cell.codepoint == '\0' { ' ' } else { cell.codepoint });
            if let Some(suffix) = self.combining_suffix(cell.combining_suffix_id) {
                out.push_str(suffix);
            }
        }
    }

    /// Appends what one row reads as, without the trailing spaces.
    pub fn row_text_trimmed(&self, row: u16, out: &mut String) {
        let mut text = String::new();
        self.row_text(row, &mut text);
        out.push_str(text.trim_end_matches(' '));
    }

    /// Appends one row with its SGR attributes, dropping hyperlinks and the
    /// trailing cells that carry nothing.
    pub fn row_styled_text_trimmed(&self, row: u16, out: &mut String) {
        if row == 0 || row > self.rows {
            return;
        }
        let plain = Style::default();
        let mut last_col = 0;
        for col in 1..=self.cols {
            let Some(cell) = self.cell_at(row, col) else {
                continue;
            };
            if cell.width == 0 {
                continue;
            }
            let style = Style {
                hyperlink_id: 0,
                ..cell.style
            };
            let suffix = self.combining_suffix(cell.combining_suffix_id);
            if cell.codepoint != ' ' || suffix.is_some_and(|text| !text.is_empty()) || style != plain {
                last_col = col;
            }
        }

        let mut active_style = plain;
        for col in 1..=last_col {
            let Some(cell) = self.cell_at(row, col) else {
                continue;
            };
            if cell.width == 0 {
                continue;
            }
            let style = Style {
                hyperlink_id: 0,
                ..cell.style
            };
            if active_style != style {
                emit_sgr_transition(out, style);
                active_style = style;
            }
            emit_codepoint(out, cell.codepoint);
            if let Some(suffix) = self.combining_suffix(cell.combining_suffix_id) {
                out.push_str(suffix);
            }
        }
        if active_style != plain {
            out.push_str("\x1b[0m");
        }
    }

    /// A copy of the cell grid alone.
    ///
    /// Cursor, modes and parser state start over, because this is a frame
    /// buffer to compare against rather than a point to resume feeding from.
    #[must_use]
    pub fn frame_copy(&self) -> Self {
        Self {
            rows: self.rows,
            cols: self.cols,
            cells: self.cells.clone(),
            row_origin: self.row_origin,
            cursor_row: 1,
            cursor_col: 1,
            autowrap: true,
            pending_wrap: false,
            cursor_visible: true,
            cursor_shape: crate::render::CursorShape::Block,
            cursor_blinking: true,
            scroll_top: 1,
            scroll_bottom: self.rows,
            origin_mode: false,
            insert_mode: false,
            bracketed_paste: false,
            mouse_modes: 0,
            focus_tracking: false,
            application_cursor_keys: false,
            application_keypad: false,
            keyboard_protocol: false,
            tab_stops: self.tab_stops.clone(),
            sync_active: false,
            sync_buffer: Vec::new(),
            defer_sync_updates: true,
            current_style: Style::default(),
            state: State::Normal,
            csi_params: [0; super::MAX_CSI_PARAMS],
            csi_param_count: 0,
            csi_has_digit: false,
            csi_private: 0,
            csi_intermediates: [0; super::MAX_CSI_INTERMEDIATES],
            csi_intermediate_count: 0,
            osc_saw_esc: false,
            osc_buffer: Vec::new(),
            dcs_saw_esc: false,
            dcs_buffer: Vec::new(),
            utf8_buffer: [0; 4],
            utf8_len: 0,
            utf8_expected: 0,
            hyperlink_pool: self.hyperlink_pool.clone(),
            hyperlink_pool_bytes: self.hyperlink_pool_bytes,
            next_hyperlink_compaction_at: self.next_hyperlink_compaction_at,
            combining_suffix_pool: self.combining_suffix_pool.clone(),
            combining_pool_bytes: self.combining_pool_bytes,
            active_hyperlink_params: Vec::new(),
            saved_normal_screen: None,
            saved_cursor: None,
            last_printable_idx: None,
            last_column_write: None,
        }
    }

    /// Appends the escape sequences that turn a terminal showing `self` into
    /// one showing `next`.
    pub fn diff_to(&self, next: &Self, out: &mut String) {
        self.diff_band(next, 1, next.rows, out);
    }

    /// Appends the escape sequences for one inclusive band of rows, leaving
    /// everything outside it alone.
    ///
    /// An empty band emits nothing, and no sequence puts the cursor anywhere in
    /// particular at the end, so a caller that needs it there emits its own.
    pub fn diff_band(&self, next: &Self, top_row: u16, bottom_row: u16, out: &mut String) {
        debug_assert!(self.rows == next.rows && self.cols == next.cols);
        if bottom_row < top_row {
            return;
        }
        let top = top_row.max(1);
        let bottom = bottom_row.min(next.rows);

        let mut current_style = self.current_style;
        let mut current_hyperlink = self.current_style.hyperlink_id;
        for row in top..=bottom {
            let previous_base = self.row_base(row);
            let next_base = next.row_base(row);
            let mut first = 0;
            let mut last = 0;
            for col in 0..next.cols {
                let offset = usize::from(col);
                if !cells_equal(
                    self,
                    self.cells[previous_base + offset],
                    next,
                    next.cells[next_base + offset],
                ) {
                    if first == 0 {
                        first = col + 1;
                    }
                    last = col + 1;
                }
            }
            if first == 0 {
                continue;
            }

            // A cursor-addressed row reopens its link: tmux ends an active one
            // at an automatic wrap.
            if current_hyperlink != 0 {
                out.push_str("\x1b]8;;\x1b\\");
                current_hyperlink = 0;
            }
            let _ = write!(out, "\x1b[{row};{first}H");
            // Repainting one wide glyph across another can leave both cells
            // blank on a real terminal unless the old span is erased first.
            if has_shifted_wide_cell_overlap(self, next, row, first, last) {
                let _ = write!(out, "\x1b[{}X", last - first + 1);
            }

            let mut col = first;
            while col <= last {
                let cell = next.cells[next_base + usize::from(col) - 1];
                if cell.width == 0 {
                    col += 1;
                    continue;
                }
                if cell.style != current_style {
                    emit_sgr_transition(out, cell.style);
                    current_style = cell.style;
                }
                if cell.style.hyperlink_id != current_hyperlink {
                    emit_hyperlink_transition(out, next, current_hyperlink, cell.style.hyperlink_id);
                    current_hyperlink = cell.style.hyperlink_id;
                }
                if cell.codepoint == '│' {
                    let _ = write!(out, "\x1b[{col}G");
                }
                let suffix = next.combining_suffix(cell.combining_suffix_id);
                // With DECAWM off, a terminal can drop the suffix codepoints of
                // a display unit whose base ends at the right margin.
                let guard_margin_suffix = !self.autowrap && cell.width == 2 && col + 1 == next.cols && suffix.is_some();
                if guard_margin_suffix {
                    out.push_str("\x1b[?7h");
                }
                let disputed_width = suffix.is_some_and(has_variation_selector);
                if disputed_width && cell.width == 2 {
                    out.push_str("\x1b[2X");
                }
                emit_codepoint(out, cell.codepoint);
                if let Some(bytes) = suffix {
                    out.push_str(bytes);
                }
                if guard_margin_suffix {
                    out.push_str("\x1b[?7l");
                }
                col += u16::from(cell.width);
                if disputed_width && col <= last {
                    let _ = write!(out, "\x1b[{col}G");
                }
            }
        }

        if current_style != Style::default() {
            out.push_str("\x1b[0m");
        }
        if current_hyperlink != 0 {
            out.push_str("\x1b]8;;\x1b\\");
        }
    }

    /// Appends what a terminal needs to resume drawing in this grid's active
    /// style and hyperlink.
    pub fn write_presentation_resume(&self, out: &mut String) {
        let presentation = Style {
            hyperlink_id: 0,
            ..self.current_style
        };
        if presentation != Style::default() {
            emit_sgr_transition(out, presentation);
        }
        if self.current_style.hyperlink_id != 0
            && let Some(url) = self.hyperlink_url(self.current_style.hyperlink_id)
        {
            emit_hyperlink_open(out, &self.active_hyperlink_params, url);
        }
    }

    /// Appends what a terminal needs to leave this grid's active style and
    /// hyperlink behind.
    pub fn write_presentation_steady(&self, out: &mut String) {
        let presentation = Style {
            hyperlink_id: 0,
            ..self.current_style
        };
        if self.current_style.hyperlink_id != 0 {
            emit_hyperlink_transition(out, self, self.current_style.hyperlink_id, 0);
        }
        if presentation != Style::default() {
            out.push_str("\x1b[0m");
        }
        if self.pending_wrap {
            out.push('\r');
        }
    }

    /// Re-emits the occupied margin glyph without advancing, restoring lazy wrap
    /// after cursor addressing. The caller enables autowrap and resumes source
    /// presentation after this sequence; no terminal state is mutated here.
    ///
    /// # Errors
    ///
    /// [`RestorePresentationFailedError::InvalidTranscriptTransition`] when the
    /// margin cell is not a wide glyph anchored at the right edge.
    pub fn write_pending_wrap_restore(&self, row: u16, out: &mut String) -> Result<(), RestorePresentationFailedError> {
        let mut col = self.cols;
        let mut cell = self
            .cell_at(row, col)
            .ok_or(RestorePresentationFailedError::InvalidTranscriptTransition)?;
        if cell.width == 0 && col > 1 {
            col -= 1;
            cell = self
                .cell_at(row, col)
                .ok_or(RestorePresentationFailedError::InvalidTranscriptTransition)?;
        }
        if cell.width == 0 || u16::from(cell.width).saturating_sub(1) != self.cols - col {
            return Err(RestorePresentationFailedError::InvalidTranscriptTransition);
        }
        let _ = write!(out, "\x1b[{row};{col}H");
        emit_sgr_transition(out, cell.style);
        emit_hyperlink_transition(out, self, 0, cell.style.hyperlink_id);
        emit_codepoint(out, cell.codepoint);
        if let Some(suffix) = self.combining_suffix(cell.combining_suffix_id) {
            out.push_str(suffix);
        }
        if cell.style.hyperlink_id != 0 {
            emit_hyperlink_transition(out, self, cell.style.hyperlink_id, 0);
        }
        if cell.style != Style::default() {
            out.push_str("\x1b[0m");
        }
        Ok(())
    }

    /// Appends the whole grid as `|row|` lines, for a golden assertion.
    pub fn snapshot(&self, out: &mut String) {
        for row in 1..=self.rows {
            out.push('|');
            self.row_text(row, out);
            out.push_str("|\n");
        }
    }
}

/// How a cell's style reads as a rendered one.
fn render_style(style: Style) -> CellStyle {
    CellStyle {
        foreground: render_color(style.fg),
        background: render_color(style.bg),
        bold: style.flags.bold,
        faint: style.flags.dim,
        italic: style.flags.italic,
        underline: style.flags.underline,
        inverse: style.flags.reverse,
        strikethrough: style.flags.strike,
    }
}

/// How an engine colour reads as a rendered one.
const fn render_color(color: Color) -> CellColor {
    match color {
        Color::Default => CellColor::Default,
        Color::Indexed(index) => CellColor::Indexed(index),
        Color::Rgb { r, g, b } => CellColor::Rgb {
            red: r,
            green: g,
            blue: b,
        },
    }
}

/// Whether two cells draw the same thing, which for a combining suffix means
/// the same text rather than the same grid-local id.
pub(super) fn cells_equal(left_grid: &Grid, left: Cell, right_grid: &Grid, right: Cell) -> bool {
    if left.codepoint != right.codepoint || left.width != right.width || left.style != right.style {
        return false;
    }
    let suffixes_match = if left.combining_suffix_id == 0 || right.combining_suffix_id == 0 {
        left.combining_suffix_id == right.combining_suffix_id
    } else {
        match (
            left_grid.combining_suffix(left.combining_suffix_id),
            right_grid.combining_suffix(right.combining_suffix_id),
        ) {
            (Some(left_suffix), Some(right_suffix)) => left_suffix == right_suffix,
            _ => false,
        }
    };
    if !suffixes_match || left.style.hyperlink_id == 0 {
        return suffixes_match;
    }
    match (
        left_grid.hyperlink(left.style.hyperlink_id),
        right_grid.hyperlink(right.style.hyperlink_id),
    ) {
        (Some(left_link), Some(right_link)) => left_link == right_link,
        _ => false,
    }
}

/// Whether a wide glyph in the band moved, which a plain repaint would leave
/// half-drawn.
fn has_shifted_wide_cell_overlap(previous: &Grid, next: &Grid, row: u16, first: u16, last: u16) -> bool {
    let previous_base = previous.row_base(row);
    let next_base = next.row_base(row);
    (first..=last).any(|col| {
        match (
            wide_cell_lead(&previous.cells, previous_base, col),
            wide_cell_lead(&next.cells, next_base, col),
        ) {
            (Some(previous_lead), Some(next_lead)) => previous_lead != next_lead,
            _ => false,
        }
    })
}

/// The column the wide glyph covering this one starts at, if a wide glyph
/// covers it at all.
fn wide_cell_lead(cells: &[Cell], row_base: usize, col: u16) -> Option<u16> {
    let index = row_base + usize::from(col) - 1;
    match cells[index].width {
        2 => Some(col),
        0 if col > 1 && cells[index - 1].width == 2 => Some(col - 1),
        _ => None,
    }
}

/// Moves from one OSC 8 hyperlink to the next, which does not need the active
/// one closed first when there is a valid one to open.
fn emit_hyperlink_transition(out: &mut String, grid: &Grid, previous_id: u32, next_id: u32) {
    if next_id == 0 {
        out.push_str("\x1b]8;;\x1b\\");
        return;
    }
    let Some(link) = grid.hyperlink(next_id) else {
        if previous_id != 0 {
            out.push_str("\x1b]8;;\x1b\\");
        }
        return;
    };
    emit_hyperlink_open(out, link.params(), link.uri());
}

/// Emits an OSC 8 open with these parameters and this URI.
fn emit_hyperlink_open(out: &mut String, params: &[u8], url: &[u8]) {
    out.push_str("\x1b]8;");
    out.push_str(&String::from_utf8_lossy(params));
    out.push(';');
    out.push_str(&String::from_utf8_lossy(url));
    out.push_str("\x1b\\");
}

/// Emits the target style outright, resetting first because what the terminal
/// currently has is not known.
fn emit_sgr_transition(out: &mut String, next: Style) {
    out.push_str("\x1b[0m");
    if next.flags.bold {
        out.push_str("\x1b[1m");
    }
    if next.flags.dim {
        out.push_str("\x1b[2m");
    }
    if next.flags.italic {
        out.push_str("\x1b[3m");
    }
    if next.flags.underline {
        out.push_str("\x1b[4m");
    }
    if next.flags.reverse {
        out.push_str("\x1b[7m");
    }
    if next.flags.strike {
        out.push_str("\x1b[9m");
    }
    emit_color(out, next.fg, ColorChannel::Foreground);
    emit_color(out, next.bg, ColorChannel::Background);
}

/// Emits the SGR sequence for one colour on one channel.
fn emit_color(out: &mut String, color: Color, channel: ColorChannel) {
    let foreground = channel == ColorChannel::Foreground;
    match color {
        Color::Default => {}
        Color::Indexed(index) if index < 8 => {
            let base = if foreground { 30 } else { 40 };
            let _ = write!(out, "\x1b[{}m", base + u16::from(index));
        }
        Color::Indexed(index) if index < 16 => {
            let base = if foreground { 90 } else { 100 };
            let _ = write!(out, "\x1b[{}m", base + u16::from(index) - 8);
        }
        Color::Indexed(index) => {
            let prefix = if foreground { 38 } else { 48 };
            let _ = write!(out, "\x1b[{prefix};5;{index}m");
        }
        Color::Rgb { r, g, b } => {
            let prefix = if foreground { 38 } else { 48 };
            let _ = write!(out, "\x1b[{prefix};2;{r};{g};{b}m");
        }
    }
}

/// Emits one codepoint, drawing the null one as the space it occupies.
/// Whether a terminal may draw the glyph at a width other than the grid's.
fn has_variation_selector(suffix: &str) -> bool {
    suffix.contains(['\u{FE0E}', '\u{FE0F}'])
}

fn emit_codepoint(out: &mut String, codepoint: char) {
    out.push(if codepoint == '\0' { ' ' } else { codepoint });
}

#[cfg(test)]
mod tests;
