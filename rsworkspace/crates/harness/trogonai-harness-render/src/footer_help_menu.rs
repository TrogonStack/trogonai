//! Help-menu row layout and rendering for footer and catalog screens.

use trogonai_harness_commands::{SlashCatalogEntry, SlashPresentationCategory, SlashSpec};
use trogonai_harness_text::width::visible_width;

use crate::facade::{RESET_STYLE, RenderTheme};
use crate::footer_render_input::HelpMenuProjection;
use crate::row_text::{append_clipped, append_single_line_ellipsized, append_spaces_to_column};

mod constants;
use constants::{INLINE_PICKER_COLUMN_GAP_WIDTH, ROOMY_HEADER_ROWS};
pub use constants::{MAX_INLINE_ROWS, MAX_VISIBLE_ITEMS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BodyRow<'specs> {
    None,
    Item { spec: &'specs SlashSpec, selected: bool },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Layout {
    match_count: usize,
    selected: usize,
    first_item: usize,
    visible_items: u16,
    body_start_row: u16,
    row_count: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BodyMeasurement {
    visible_items: u16,
    rows: u16,
}

#[expect(
    clippy::expect_used,
    reason = "the help catalog lists only commands that carry a catalog entry"
)]
fn catalog_entry(spec: &SlashSpec) -> SlashCatalogEntry {
    spec.catalog.expect("help menu items are listed slash commands")
}

/// Total rows occupied by the help menu at one terminal width.
#[must_use]
pub fn menu_row_count(projection: HelpMenuProjection<'_>, width: u16, max_rows: u16) -> u16 {
    build_layout(projection, width, max_rows).row_count
}

/// Selectable command rows visible within one row budget.
#[must_use]
pub fn visible_navigation_items_for_budget(projection: HelpMenuProjection<'_>, width: u16, row_budget: u16) -> u16 {
    build_layout(projection, width, row_budget).visible_items.max(1)
}

/// Renders one help-menu row.
#[must_use]
pub fn compose_help_menu_row(
    theme: &RenderTheme,
    projection: HelpMenuProjection<'_>,
    row_index: u16,
    width: u16,
    row_count: u16,
) -> String {
    if width == 0 || row_index >= row_count {
        return String::new();
    }

    let layout = build_layout(projection, width, row_count);
    if row_index < layout.body_start_row {
        if row_index == 0 {
            return compose_header_row(theme, projection, width);
        }
        return String::new();
    }
    if layout.match_count == 0 {
        return compose_empty_row(theme, width);
    }

    let description_col = description_column(projection, width);
    match body_row_at(projection, layout, row_index.saturating_sub(layout.body_start_row)) {
        BodyRow::None => String::new(),
        BodyRow::Item { spec, selected } => compose_command_row(theme, spec, selected, width, description_col),
    }
}

fn build_layout(projection: HelpMenuProjection<'_>, width: u16, max_rows: u16) -> Layout {
    let _ = width;
    if max_rows == 0 {
        return Layout::default();
    }

    let match_count = projection.filtered_item_count();
    let selected = if match_count == 0 {
        0
    } else {
        projection.selected_index % match_count
    };
    let show_header = max_rows > 2;
    let body_start_row = if show_header { ROOMY_HEADER_ROWS } else { 0 };

    if match_count == 0 {
        return Layout {
            body_start_row,
            row_count: max_rows.min(body_start_row + 1),
            ..Layout::default()
        };
    }

    let body_budget = max_rows.saturating_sub(body_start_row);
    let mut first_item = projection.window_start.min(match_count - 1);
    if selected < first_item {
        first_item = selected;
    }
    let mut body = measure_body(projection, first_item, body_budget);
    while usize::from(body.visible_items) > 0
        && selected >= first_item + usize::from(body.visible_items)
        && first_item < selected
    {
        first_item += 1;
        body = measure_body(projection, first_item, body_budget);
    }
    if body.visible_items == 0 {
        first_item = selected;
        body = measure_body(projection, first_item, body_budget);
    }

    Layout {
        match_count,
        selected,
        first_item,
        visible_items: body.visible_items,
        body_start_row,
        row_count: body_start_row.saturating_add(body.rows),
    }
}

fn measure_body(projection: HelpMenuProjection<'_>, first_item: usize, row_budget: u16) -> BodyMeasurement {
    let mut measurement = BodyMeasurement::default();
    let mut display_index = first_item;

    while projection.item_at(display_index).is_some() {
        let required = 1_u16;
        if measurement.rows.saturating_add(required) > row_budget {
            break;
        }
        measurement.rows = measurement.rows.saturating_add(required);
        measurement.visible_items = measurement.visible_items.saturating_add(1);
        if measurement.visible_items == MAX_VISIBLE_ITEMS {
            break;
        }
        display_index += 1;
    }

    measurement
}

fn body_row_at<'specs>(projection: HelpMenuProjection<'specs>, layout: Layout, target: u16) -> BodyRow<'specs> {
    let mut row = 0_u16;
    let mut offset = 0_usize;

    while offset < usize::from(layout.visible_items) {
        let display_index = layout.first_item + offset;
        let Some(spec) = projection.item_at(display_index) else {
            return BodyRow::None;
        };
        if row == target {
            return BodyRow::Item {
                spec,
                selected: display_index == layout.selected,
            };
        }
        row = row.saturating_add(1);
        offset += 1;
    }

    BodyRow::None
}

fn compose_header_row(theme: &RenderTheme, projection: HelpMenuProjection<'_>, width: u16) -> String {
    let mut wide = String::new();
    append_header_title(theme, &mut wide, projection.filtered_item_count());
    wide.push_str("  ");
    append_category_tab(theme, &mut wide, None, projection.category.is_none());
    for category in SlashPresentationCategory::ALL {
        wide.push_str("  ");
        append_category_tab(theme, &mut wide, Some(category), projection.category == Some(category));
    }
    if visible_width_ignoring_ansi(&wide) <= usize::from(width) {
        return clone_clipped_row(&wide, width);
    }

    let category_count = SlashPresentationCategory::ALL.len() + 1;
    let active_index = help_category_index(projection.category);
    let mut prefix_count = category_count - 1;
    while prefix_count > 0 {
        let mut packed_row = String::new();
        append_header_title(theme, &mut packed_row, projection.filtered_item_count());
        for index in 0..prefix_count {
            let category = help_category_at(index);
            packed_row.push_str("  ");
            append_category_tab(theme, &mut packed_row, category, active_index == index);
        }
        packed_row.push_str("  ");
        packed_row.push_str(&theme.dim_style);
        packed_row.push('…');
        packed_row.push_str(RESET_STYLE);
        if active_index >= prefix_count {
            packed_row.push_str("  ");
            append_category_tab(theme, &mut packed_row, projection.category, true);
        }
        if visible_width_ignoring_ansi(&packed_row) <= usize::from(width) {
            return clone_clipped_row(&packed_row, width);
        }
        prefix_count -= 1;
    }

    let mut compact = String::new();
    append_header_title(theme, &mut compact, projection.filtered_item_count());
    compact.push_str("  ");
    append_category_tab(theme, &mut compact, projection.category, true);
    if visible_width_ignoring_ansi(&compact) <= usize::from(width) {
        return clone_clipped_row(&compact, width);
    }

    compact.clear();
    append_category_tab(theme, &mut compact, projection.category, true);
    clone_clipped_row(&compact, width)
}

fn help_category_at(index: usize) -> Option<SlashPresentationCategory> {
    if index == 0 {
        None
    } else {
        Some(SlashPresentationCategory::ALL[index - 1])
    }
}

// The tab strip finds a category by its declaration order, so that order must be the order of `ALL`.
const _: () = {
    let mut index = 0;
    while index < SlashPresentationCategory::ALL.len() {
        assert!(SlashPresentationCategory::ALL[index] as usize == index);
        index += 1;
    }
};

fn help_category_index(category: Option<SlashPresentationCategory>) -> usize {
    category.map_or(0, |value| value as usize + 1)
}

fn append_header_title(theme: &RenderTheme, row: &mut String, count: usize) {
    row.push_str(&theme.selected_completion_style);
    let title = format!("Commands {count}");
    row.push_str(&title);
    row.push_str(RESET_STYLE);
}

fn append_category_tab(
    theme: &RenderTheme,
    row: &mut String,
    category: Option<SlashPresentationCategory>,
    active: bool,
) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(category.map_or("All", SlashPresentationCategory::label));
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn compose_command_row(
    theme: &RenderTheme,
    spec: &SlashSpec,
    selected: bool,
    width: u16,
    description_col: usize,
) -> String {
    let catalog = catalog_entry(spec);
    let mut row = String::new();
    let indent: usize = if width <= 2 { 0 } else { 2 };
    let gutter = if description_col >= indent + INLINE_PICKER_COLUMN_GAP_WIDTH {
        INLINE_PICKER_COLUMN_GAP_WIDTH
    } else {
        0
    };

    if indent > 0 {
        row.push_str("  ");
    }

    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(
        &mut row,
        spec.command,
        description_col.saturating_sub(indent).saturating_sub(gutter),
    );
    row.push_str(RESET_STYLE);
    append_spaces_to_column(&mut row, description_col);

    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(
        &mut row,
        catalog.completion_description,
        usize::from(width).saturating_sub(description_col),
    );
    row.push_str(RESET_STYLE);
    row
}

fn description_column(projection: HelpMenuProjection<'_>, width: u16) -> usize {
    let indent: usize = if width <= 2 { 0 } else { 2 };
    let mut widest_command_width = 0_usize;
    let mut display_index = 0_usize;

    while let Some(spec) = projection.item_at(display_index) {
        widest_command_width = widest_command_width.max(visible_width(spec.command));
        display_index += 1;
    }

    indent
        .saturating_add(widest_command_width)
        .saturating_add(INLINE_PICKER_COLUMN_GAP_WIDTH)
        .min(usize::from(width))
}

fn compose_empty_row(theme: &RenderTheme, width: u16) -> String {
    let mut row = String::new();
    row.push_str(&theme.dim_style);
    append_single_line_ellipsized(&mut row, "No commands found.", usize::from(width));
    row.push_str(RESET_STYLE);
    row
}

fn clone_clipped_row(text: &str, width: u16) -> String {
    let mut row = String::new();
    append_clipped(&mut row, text, width);
    row
}

fn visible_width_ignoring_ansi(text: &str) -> usize {
    trogonai_harness_text::width::visible_width_ignoring_ansi(text)
}

#[cfg(test)]
mod tests;
