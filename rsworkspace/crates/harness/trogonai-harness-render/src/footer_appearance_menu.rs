//! Appearance-menu row composition for the footer band.
//!
//! This module remains only so older footer paint paths that still name the menu can compile;
//! it never paints rows.

use crate::facade::RenderTheme;
pub use crate::footer_render_input::AppearanceMenuProjection;

mod constants;
pub use constants::ROW_COUNT;

/// Composes one appearance-menu row for the footer picker band.
#[must_use]
pub fn compose_appearance_menu_row(
    _theme: &RenderTheme,
    _projection: &AppearanceMenuProjection,
    _row_index: u16,
    _visible_rows: u16,
    _width: u16,
) -> String {
    String::new()
}
