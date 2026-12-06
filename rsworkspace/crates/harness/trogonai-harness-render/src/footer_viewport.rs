//! Footer frame ownership, pointer mapping, and surface painting.

use crate::frame_surface::{FrameSurface, FrameSurfaceError, OwnerWritePolicy};
use crate::paint_plan::{CellOwner, FooterPaintResult, FrameCursorTarget};

/// Committed row geometry for the footer band.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Geometry {
    /// Outer top of the trogonai-owned footer band.
    pub top: u16,
    /// Row containing the top divider.
    pub top_divider: u16,
    /// Base row of the primary composer input.
    pub input_base: u16,
    /// First physical row of the committed primary composer window.
    pub input_first: u16,
    /// First logical visual row of the committed primary composer window.
    pub input_window_first: usize,
    /// Row containing the bottom divider.
    pub bottom_divider: u16,
    /// Row containing the footer hint.
    pub hint: u16,
    /// Optional row containing transient activity.
    pub activity_row: Option<u16>,
    /// Number of rows reserved for activity.
    pub activity_reserved_rows: u16,
}

impl Default for Geometry {
    fn default() -> Self {
        Self {
            top: 1,
            top_divider: 1,
            input_base: 1,
            input_first: 0,
            input_window_first: 0,
            bottom_divider: 1,
            hint: 1,
            activity_row: None,
            activity_reserved_rows: 0,
        }
    }
}

impl Geometry {
    /// Maps a one-based terminal pointer cell into the committed input window.
    #[must_use]
    pub fn input_pointer_position(self, row: u16, column: u16, prefix_cells: u16) -> Option<InputPointerPosition> {
        if self.input_first == 0 || row < self.input_first || row > self.input_base || column == 0 {
            return None;
        }
        Some(InputPointerPosition {
            row_index: self.input_window_first + usize::from(row - self.input_first),
            content_column: usize::from((column - 1).saturating_sub(prefix_cells)),
        })
    }
}

/// Pointer position within the logical composer content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputPointerPosition {
    /// Zero-based logical visual row.
    pub row_index: usize,
    /// Zero-based content column after removing composer chrome.
    pub content_column: usize,
}

/// One-based terminal cursor position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cursor {
    /// Terminal row.
    pub row: u16,
    /// Terminal column.
    pub col: u16,
}

impl Default for Cursor {
    fn default() -> Self {
        Self { row: 1, col: 1 }
    }
}

/// One owned footer row ready for surface composition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposedFooterRow {
    /// One-based target row.
    pub row: u16,
    /// ANSI-styled row bytes.
    pub text: Vec<u8>,
}

/// A complete footer frame before it is painted into a surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposedFooterFrame {
    /// Rows to paint.
    pub rows: Vec<ComposedFooterRow>,
    /// Desired terminal cursor.
    pub cursor: Cursor,
    /// Whether the cursor should remain visible.
    pub cursor_visible: bool,
    /// Whether the composed frame contains a visible danger status.
    pub danger_status_visible: bool,
}

impl Default for ComposedFooterFrame {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            cursor: Cursor::default(),
            cursor_visible: true,
            danger_status_visible: false,
        }
    }
}

impl ComposedFooterFrame {
    /// Transfers an owned row into this frame.
    pub fn push_composed_row(&mut self, row: u16, text: Vec<u8>) {
        self.rows.push(ComposedFooterRow { row, text });
    }
}

/// Last committed footer frame and its repaint state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FooterViewport {
    /// Committed footer geometry.
    pub geometry: Geometry,
    /// Committed footer rows.
    pub rows: Vec<ComposedFooterRow>,
    /// Committed cursor position.
    pub cursor: Cursor,
    /// Whether the committed cursor is visible.
    pub cursor_visible: bool,
    /// Whether valid footer geometry has been committed.
    pub has_frame: bool,
    /// Whether an external clear may have blanked footer cells.
    pub externally_invalidated: bool,
    /// One-frame diagnostic flag for notable paint changes.
    pub trace_paint_frame: bool,
}

impl Default for FooterViewport {
    fn default() -> Self {
        Self {
            geometry: Geometry::default(),
            rows: Vec::new(),
            cursor: Cursor::default(),
            cursor_visible: true,
            has_frame: false,
            externally_invalidated: false,
            trace_paint_frame: false,
        }
    }
}

impl FooterViewport {
    /// Installs a composed frame by transferring its owned rows.
    pub fn install_composed_frame(&mut self, geometry: Geometry, composed: &mut ComposedFooterFrame) {
        self.rows = std::mem::take(&mut composed.rows);
        self.geometry = geometry;
        self.cursor = composed.cursor;
        self.cursor_visible = composed.cursor_visible;
        self.has_frame = true;
    }

    /// Marks the committed footer dirty after an external terminal clear.
    pub fn invalidate_after_external_clear(&mut self) {
        if self.has_frame {
            self.externally_invalidated = true;
        }
    }

    /// Clears the external invalidation marker after a successful repaint.
    pub fn clear_external_invalidation(&mut self) {
        self.externally_invalidated = false;
    }

    /// Transfers an owned row into the committed frame.
    pub fn push_owned_row(&mut self, row: u16, text: Vec<u8>) {
        self.rows.push(ComposedFooterRow { row, text });
    }

    /// Sets and shows the committed cursor.
    pub fn set_cursor(&mut self, row: u16, col: u16) {
        self.cursor = Cursor { row, col };
        self.cursor_visible = true;
    }
}

/// Paints a composed footer into its planned surface band.
pub fn paint_footer_into_surface(
    surface: &mut FrameSurface,
    frame: &ComposedFooterFrame,
) -> Result<FooterPaintResult, FrameSurfaceError> {
    let mut painted_rows = 0;
    let mut top_row = 0;

    for row in &frame.rows {
        if !surface.plan.footer_band.contains_row(row.row) {
            return Err(FrameSurfaceError::WriteOutsideBand);
        }
        let result =
            surface.write_ansi_band_no_wrap(row.row, 1, &row.text, CellOwner::Footer, OwnerWritePolicy::SameOwner)?;
        if result.rows_touched > 1 {
            return Err(FrameSurfaceError::AnsiBandOverflow);
        }
        if top_row == 0 || row.row < top_row {
            top_row = row.row;
        }
        painted_rows += 1;
    }

    let planned_visible = surface.plan.cursor_target.is_none_or(|cursor| cursor.visible);
    surface.set_cursor_target(FrameCursorTarget {
        row: frame.cursor.row,
        col: frame.cursor.col,
        visible: frame.cursor_visible && planned_visible,
    });

    Ok(FooterPaintResult {
        painted_rows,
        top_row,
        cursor_row: frame.cursor.row,
        cursor_col: frame.cursor.col,
    })
}

#[cfg(test)]
mod tests;
