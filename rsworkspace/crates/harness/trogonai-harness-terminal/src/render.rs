//! A terminal's screen, as a grid of cells.

use serde::{Deserialize, Serialize};

use crate::limits::{MAX_CELL_TEXT_BYTES, MAX_DIMENSION, MAX_RENDER_SNAPSHOT_BYTES};

/// A size that is zero in one direction, or larger than a terminal may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a terminal has between one and {MAX_DIMENSION} rows and columns")]
pub struct InvalidDimensionsError;

/// The name [`InvalidDimensionsError`] had before every error type ended in `Error`.
pub type InvalidDimensions = InvalidDimensionsError;

/// How large a terminal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "DimensionsWire", into = "DimensionsWire")]
pub struct Dimensions {
    rows: u16,
    columns: u16,
}

impl Dimensions {
    /// A terminal of this size.
    ///
    /// # Errors
    ///
    /// [`InvalidDimensionsError`] when either measure is zero or above
    /// [`MAX_DIMENSION`].
    pub const fn new(rows: u16, columns: u16) -> Result<Self, InvalidDimensionsError> {
        if rows == 0 || columns == 0 || rows > MAX_DIMENSION || columns > MAX_DIMENSION {
            Err(InvalidDimensionsError)
        } else {
            Ok(Self { rows, columns })
        }
    }

    /// How many rows.
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.rows
    }

    /// How many columns.
    #[must_use]
    pub const fn columns(self) -> u16 {
        self.columns
    }

    /// How many cells a screen this size has.
    #[must_use]
    pub const fn cell_count(self) -> usize {
        self.rows as usize * self.columns as usize
    }
}

/// What a cursor looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShape {
    /// A filled rectangle.
    #[default]
    Block,
    /// A line under the cell.
    Underline,
    /// A line beside the cell.
    Bar,
}

/// Where the cursor is and what it looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RenderCursor {
    /// Which row it is on, counting from zero.
    pub row: u16,
    /// Which column it is on, counting from zero.
    pub column: u16,
    /// Whether it is drawn.
    pub visible: bool,
    /// What it looks like.
    pub shape: CursorShape,
    /// Whether it blinks.
    pub blinking: bool,
}

impl RenderCursor {
    /// A visible blinking block at this position.
    #[must_use]
    pub const fn at(row: u16, column: u16) -> Self {
        Self {
            row,
            column,
            visible: true,
            shape: CursorShape::Block,
            blinking: true,
        }
    }
}

/// The modes a terminal is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalModes {
    /// Drawing on the alternate screen.
    pub alternate_screen: bool,
    /// Rows are numbered from the top of the scrolling region.
    pub origin: bool,
    /// Text wraps at the right edge.
    pub autowrap: bool,
    /// Typing pushes what is there aside.
    pub insert: bool,
    /// A paste is marked as one.
    pub bracketed_paste: bool,
    /// The mouse is reported.
    pub mouse_tracking: bool,
    /// Focus is reported.
    pub focus_tracking: bool,
    /// The arrow keys send application sequences.
    pub application_cursor_keys: bool,
    /// The keypad sends application sequences.
    pub application_keypad: bool,
    /// The extended keyboard protocol is in use.
    pub keyboard_protocol: bool,
    /// Updates are drawn all at once.
    pub synchronized_updates: bool,
}

impl Default for TerminalModes {
    /// What a terminal is in before anything has changed it.
    ///
    /// Wrapping is the only one that starts on, which is what a terminal does
    /// when nothing has asked it to do otherwise.
    fn default() -> Self {
        Self {
            alternate_screen: false,
            origin: false,
            autowrap: true,
            insert: false,
            bracketed_paste: false,
            mouse_tracking: false,
            focus_tracking: false,
            application_cursor_keys: false,
            application_keypad: false,
            keyboard_protocol: false,
            synchronized_updates: false,
        }
    }
}

/// What colour a cell is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(from = "CellColorWire", into = "CellColorWire")]
pub enum CellColor {
    /// Whatever the terminal draws in.
    #[default]
    Default,
    /// A colour from the terminal's palette.
    Indexed(u8),
    /// A colour named outright.
    Rgb {
        /// How much red.
        red: u8,
        /// How much green.
        green: u8,
        /// How much blue.
        blue: u8,
    },
}

/// How a cell is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct CellStyle {
    /// The colour of the text.
    pub foreground: CellColor,
    /// The colour behind it.
    pub background: CellColor,
    /// Drawn heavier.
    pub bold: bool,
    /// Drawn lighter.
    pub faint: bool,
    /// Drawn slanted.
    pub italic: bool,
    /// Drawn with a line under it.
    pub underline: bool,
    /// Drawn with the colours swapped.
    pub inverse: bool,
    /// Drawn with a line through it.
    pub strikethrough: bool,
}

/// What kind of thing a cell holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellKind {
    /// Nothing.
    #[default]
    Blank,
    /// One character, one column wide.
    Single,
    /// One character, two columns wide.
    Wide,
    /// The second column of a wide character.
    Continuation,
}

/// One cell of a terminal's screen.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct RenderCell {
    /// What kind of thing it holds.
    pub kind: CellKind,
    /// The character in it, which is empty for a blank or a continuation.
    pub text: String,
    /// How it is drawn.
    pub style: CellStyle,
}

pub use crate::constants::MAX_RENDER_CELLS;

/// A grid that is not a screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidRenderSnapshotError {
    /// The size is not a size a terminal has.
    #[error("{0}")]
    Dimensions(#[from] InvalidDimensionsError),
    /// There are not exactly rows times columns cells, or the cursor is off the
    /// grid.
    #[error("a screen is exactly as many cells as it has rows and columns, with the cursor on it")]
    Shape,
    /// A cell holds something its kind cannot hold, or a wide character is not
    /// followed by its continuation.
    #[error("a cell holds what its kind holds, and a wide character takes the column after it")]
    Cell,
    /// The screen is larger than one may be.
    #[error("a screen is at most {MAX_RENDER_SNAPSHOT_BYTES} bytes")]
    TooLarge,
}

/// The name [`InvalidRenderSnapshotError`] had before every error type ended in `Error`.
pub type InvalidRenderSnapshot = InvalidRenderSnapshotError;

/// A terminal's screen at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RenderSnapshotWire", into = "RenderSnapshotWire")]
pub struct RenderSnapshot {
    dimensions: Dimensions,
    cursor: RenderCursor,
    modes: TerminalModes,
    cells: Vec<RenderCell>,
}

impl RenderSnapshot {
    /// A screen, if the grid is one.
    ///
    /// # Errors
    ///
    /// [`InvalidRenderSnapshotError`] when the cells are not exactly the size the
    /// dimensions say, the cursor is off the grid, a cell holds something its
    /// kind cannot hold, a wide character is not followed by exactly one
    /// continuation, or the whole thing is larger than a screen may be.
    pub fn new(
        dimensions: Dimensions,
        cursor: RenderCursor,
        modes: TerminalModes,
        cells: Vec<RenderCell>,
    ) -> Result<Self, InvalidRenderSnapshotError> {
        if cursor.row >= dimensions.rows() || cursor.column >= dimensions.columns() {
            return Err(InvalidRenderSnapshotError::Shape);
        }
        let cell_count = dimensions.cell_count();
        if cell_count > MAX_RENDER_CELLS {
            return Err(InvalidRenderSnapshotError::TooLarge);
        }
        if cell_count != cells.len() {
            return Err(InvalidRenderSnapshotError::Shape);
        }
        check_size(&cells)?;
        check_cells(&cells, dimensions.columns() as usize)?;
        Ok(Self {
            dimensions,
            cursor,
            modes,
            cells,
        })
    }

    /// How large the screen is.
    #[must_use]
    pub const fn dimensions(&self) -> Dimensions {
        self.dimensions
    }

    /// Where the cursor is.
    #[must_use]
    pub const fn cursor(&self) -> RenderCursor {
        self.cursor
    }

    /// What modes the terminal is in.
    #[must_use]
    pub const fn modes(&self) -> TerminalModes {
        self.modes
    }

    /// The cells, row by row.
    #[must_use]
    pub fn cells(&self) -> &[RenderCell] {
        &self.cells
    }
}

/// A size as it is written down, which is two numbers and no promise.
#[derive(Serialize, Deserialize)]
struct DimensionsWire {
    rows: u16,
    columns: u16,
}

impl TryFrom<DimensionsWire> for Dimensions {
    type Error = InvalidDimensionsError;

    fn try_from(wire: DimensionsWire) -> Result<Self, Self::Error> {
        Self::new(wire.rows, wire.columns)
    }
}

impl From<Dimensions> for DimensionsWire {
    fn from(dimensions: Dimensions) -> Self {
        Self {
            rows: dimensions.rows,
            columns: dimensions.columns,
        }
    }
}

/// A colour as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CellColorWire {
    Default {},
    Indexed(u8),
    Rgb { red: u8, green: u8, blue: u8 },
}

impl From<CellColorWire> for CellColor {
    fn from(wire: CellColorWire) -> Self {
        match wire {
            CellColorWire::Default {} => Self::Default,
            CellColorWire::Indexed(index) => Self::Indexed(index),
            CellColorWire::Rgb { red, green, blue } => Self::Rgb { red, green, blue },
        }
    }
}

impl From<CellColor> for CellColorWire {
    fn from(color: CellColor) -> Self {
        match color {
            CellColor::Default => Self::Default {},
            CellColor::Indexed(index) => Self::Indexed(index),
            CellColor::Rgb { red, green, blue } => Self::Rgb { red, green, blue },
        }
    }
}

/// A screen as it is written down, which is a grid and no promise.
#[derive(Serialize, Deserialize)]
struct RenderSnapshotWire {
    dimensions: Dimensions,
    cursor: RenderCursor,
    modes: TerminalModes,
    cells: Vec<RenderCell>,
}

impl TryFrom<RenderSnapshotWire> for RenderSnapshot {
    type Error = InvalidRenderSnapshotError;

    fn try_from(wire: RenderSnapshotWire) -> Result<Self, Self::Error> {
        Self::new(wire.dimensions, wire.cursor, wire.modes, wire.cells)
    }
}

impl From<RenderSnapshot> for RenderSnapshotWire {
    fn from(snapshot: RenderSnapshot) -> Self {
        Self {
            dimensions: snapshot.dimensions,
            cursor: snapshot.cursor,
            modes: snapshot.modes,
            cells: snapshot.cells,
        }
    }
}

fn check_size(cells: &[RenderCell]) -> Result<(), InvalidRenderSnapshotError> {
    let mut total = cells
        .len()
        .checked_mul(std::mem::size_of::<RenderCell>())
        .ok_or(InvalidRenderSnapshotError::TooLarge)?;
    for cell in cells {
        if cell.text.len() > MAX_CELL_TEXT_BYTES {
            return Err(InvalidRenderSnapshotError::TooLarge);
        }
        total = total
            .checked_add(cell.text.len())
            .ok_or(InvalidRenderSnapshotError::TooLarge)?;
        if total > MAX_RENDER_SNAPSHOT_BYTES {
            return Err(InvalidRenderSnapshotError::TooLarge);
        }
    }
    Ok(())
}

fn check_cells(cells: &[RenderCell], columns: usize) -> Result<(), InvalidRenderSnapshotError> {
    for (index, cell) in cells.iter().enumerate() {
        match cell.kind {
            CellKind::Blank | CellKind::Continuation => {
                if !cell.text.is_empty() {
                    return Err(InvalidRenderSnapshotError::Cell);
                }
            }
            CellKind::Single | CellKind::Wide => {
                if cell.text.is_empty() {
                    return Err(InvalidRenderSnapshotError::Cell);
                }
            }
        }
        let column = index % columns;
        match cell.kind {
            CellKind::Wide => {
                let follows_on = column + 1 < columns
                    && cells
                        .get(index + 1)
                        .is_some_and(|next| next.kind == CellKind::Continuation);
                if !follows_on {
                    return Err(InvalidRenderSnapshotError::Cell);
                }
            }
            CellKind::Continuation => {
                let follows = column > 0 && cells[index - 1].kind == CellKind::Wide;
                if !follows {
                    return Err(InvalidRenderSnapshotError::Cell);
                }
            }
            CellKind::Blank | CellKind::Single => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
