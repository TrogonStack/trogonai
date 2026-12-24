//! Semantic comparison of cells whose resource identifiers are pool-local.

use trogonai_harness_terminal::engine::{Cell, Grid, Style};

use crate::frame_surface::{FrameCell, FrameSurface};

/// Compares cells from two grids, resolving pool-local resources by value.
#[must_use]
pub fn grid_cells_equal(left_grid: &Grid, left: Cell, right_grid: &Grid, right: Cell) -> bool {
    if !base_cells_equal(
        left.codepoint,
        left.width,
        left.style,
        right.codepoint,
        right.width,
        right.style,
    ) {
        return false;
    }
    if !resource_ids_match_by_bytes(
        left.combining_suffix_id,
        right.combining_suffix_id,
        left_grid.combining_suffix(left.combining_suffix_id).map(str::as_bytes),
        right_grid
            .combining_suffix(right.combining_suffix_id)
            .map(str::as_bytes),
    ) {
        return false;
    }
    resource_ids_match_by_bytes(
        left.style.hyperlink_id,
        right.style.hyperlink_id,
        left_grid.hyperlink_url(left.style.hyperlink_id),
        right_grid.hyperlink_url(right.style.hyperlink_id),
    ) && resource_ids_match_by_bytes(
        left.style.hyperlink_id,
        right.style.hyperlink_id,
        left_grid.hyperlink_params(left.style.hyperlink_id),
        right_grid.hyperlink_params(right.style.hyperlink_id),
    )
}

/// Compares a grid cell with a frame-surface cell by resolving their resources.
#[must_use]
pub fn grid_surface_cells_equal(grid: &Grid, grid_cell: Cell, surface: &FrameSurface, surface_cell: FrameCell) -> bool {
    if !base_cells_equal(
        grid_cell.codepoint,
        grid_cell.width,
        grid_cell.style,
        surface_cell.codepoint,
        surface_cell.width,
        surface_cell.style,
    ) {
        return false;
    }
    if !resource_ids_match_by_bytes(
        grid_cell.combining_suffix_id,
        surface_cell.combining_suffix_id,
        grid.combining_suffix(grid_cell.combining_suffix_id).map(str::as_bytes),
        surface
            .combining_suffix(surface_cell.combining_suffix_id)
            .map(str::as_bytes),
    ) {
        return false;
    }
    resource_ids_match_by_bytes(
        grid_cell.style.hyperlink_id,
        surface_cell.style.hyperlink_id,
        grid.hyperlink_url(grid_cell.style.hyperlink_id),
        surface.hyperlink_url(surface_cell.style.hyperlink_id),
    ) && resource_ids_match_by_bytes(
        grid_cell.style.hyperlink_id,
        surface_cell.style.hyperlink_id,
        grid.hyperlink_params(grid_cell.style.hyperlink_id),
        surface.hyperlink_params(surface_cell.style.hyperlink_id),
    )
}

fn base_cells_equal(
    left_codepoint: char,
    left_width: u8,
    left_style: Style,
    right_codepoint: char,
    right_width: u8,
    right_style: Style,
) -> bool {
    left_codepoint == right_codepoint
        && left_width == right_width
        && left_style.fg == right_style.fg
        && left_style.bg == right_style.bg
        && left_style.flags == right_style.flags
}

fn resource_ids_match_by_bytes(
    left_id: u32,
    right_id: u32,
    left_bytes: Option<&[u8]>,
    right_bytes: Option<&[u8]>,
) -> bool {
    if left_id == 0 || right_id == 0 {
        return left_id == right_id;
    }
    left_bytes.zip(right_bytes).is_some_and(|(left, right)| left == right)
}

#[cfg(test)]
mod tests;
