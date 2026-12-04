//! What the engine's own tests assert with.

use super::Grid;
use super::snapshot::cells_equal;

/// Asserts a row reads as this text once trailing blanks are dropped.
#[track_caller]
pub(super) fn expect_row(grid: &Grid, row: u16, expected: &str) {
    let mut text = String::new();
    grid.row_text_trimmed(row, &mut text);
    assert_eq!(text, expected, "row {row}");
}

/// Asserts every wide glyph on the grid is followed by exactly the
/// continuation cell it needs, and that no continuation stands alone.
#[track_caller]
pub(super) fn expect_wide_cell_invariant(grid: &Grid) {
    for row in 1..=grid.rows {
        for col in 1..=grid.cols {
            let cell = grid.cell_at(row, col).expect("a cell inside the grid");
            match cell.width {
                0 => {
                    assert!(col > 1, "a continuation cell at column 1");
                    let lead = grid.cell_at(row, col - 1).expect("a cell inside the grid");
                    assert_eq!(lead.width, 2, "a continuation without a wide lead");
                    assert_eq!(cell.codepoint, '\0');
                    assert_eq!(cell.style, lead.style);
                }
                1 => {}
                2 => {
                    assert!(col < grid.cols, "a wide glyph in the last column");
                    let next = grid.cell_at(row, col + 1).expect("a cell inside the grid");
                    assert_eq!(next.width, 0, "a wide glyph without a continuation");
                    assert_eq!(next.codepoint, '\0');
                    assert_eq!(next.style, cell.style);
                }
                other => panic!("a cell is {other} columns wide"),
            }
        }
    }
}

/// Asserts two grids show the same thing, row for row.
#[track_caller]
pub(super) fn expect_grids_equal(left: &Grid, right: &Grid) {
    assert_eq!(left.rows, right.rows);
    assert_eq!(left.cols, right.cols);
    for row in 1..=left.rows {
        for col in 1..=left.cols {
            let one = left.cell_at(row, col).expect("a cell inside the grid");
            let other = right.cell_at(row, col).expect("a cell inside the grid");
            assert!(
                cells_equal(left, one, right, other),
                "row {row} column {col}: {one:?} against {other:?}"
            );
        }
    }
}

/// A grid of this size, fed these bytes.
pub(super) fn grid_of(cols: u16, rows: u16, bytes: &str) -> Grid {
    let mut grid = Grid::new(cols, rows).expect("a grid of a usable size");
    grid.feed(bytes.as_bytes()).expect("bytes within the bounds");
    grid
}
