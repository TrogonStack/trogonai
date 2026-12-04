//! Settings-menu row layout and composition for the footer and settings screen.

use std::fmt::Write as _;

use trogonai_harness_config::{Category, SettingId, Snapshot, option_at, option_count};
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};

use crate::facade::{RESET_STYLE, RenderTheme};
use crate::footer_render_input::{ModelMenuLoadState, SettingsMenuProjection};
use crate::row_text::{append_clipped, append_single_line_ellipsized, append_spaces_to_column};

mod constants;
pub use constants::MAX_INLINE_ROWS;
use constants::{INLINE_PICKER_COLUMN_GAP_WIDTH, ROOMY_HEADER_ROWS};

fn inline_model_row_count(projection: &SettingsMenuProjection) -> u16 {
    if !projection.models.active {
        return 0;
    }
    if projection.models.load_state != ModelMenuLoadState::Ready || projection.models.filtered_item_count() == 0 {
        return 1;
    }
    u16::try_from(projection.models.filtered_item_count().min(6)).unwrap_or(u16::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyRow {
    None,
    Item { display_index: usize, selected: bool },
    Model { visible_offset: usize },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Layout {
    match_count: usize,
    selected: usize,
    first_item: usize,
    visible_items: u16,
    body_start_row: u16,
    row_count: u16,
    model_only: bool,
}

/// Rows needed to present the settings menu at the given width and budget.
#[must_use]
pub fn menu_row_count(projection: &SettingsMenuProjection, width: u16, max_rows: u16) -> u16 {
    build_browse_layout(projection, width, max_rows).row_count
}

/// Visible navigation items guaranteed to fit within `row_budget`.
#[must_use]
pub fn visible_navigation_items_for_budget(projection: &SettingsMenuProjection, width: u16, row_budget: u16) -> u16 {
    build_browse_layout(projection, width, row_budget).visible_items.max(1)
}

/// Composes one settings-menu row, or an empty string when the row is blank.
#[must_use]
pub fn compose_settings_menu_row(
    theme: &RenderTheme,
    projection: &SettingsMenuProjection,
    row_index: u16,
    width: u16,
    row_count: u16,
) -> String {
    if width == 0 || row_index >= row_count {
        return String::new();
    }

    let layout = build_browse_layout(projection, width, row_count);
    if row_index < layout.body_start_row {
        if row_index == 0 {
            return compose_browse_header(theme, projection, width);
        }
        return String::new();
    }
    if layout.match_count == 0 {
        return compose_empty_row(theme, width);
    }
    let value_col = value_column(projection, width);
    match browse_body_row_at(projection, layout, row_index - layout.body_start_row) {
        BodyRow::None => String::new(),
        BodyRow::Item {
            display_index,
            selected,
        } => projection.item_at(display_index).map_or_else(String::new, |item| {
            compose_item_row(theme, &projection.snapshot, item, selected, width, value_col)
        }),
        BodyRow::Model { visible_offset } => compose_model_row(theme, projection, visible_offset, width, value_col),
    }
}

fn build_browse_layout(projection: &SettingsMenuProjection, width: u16, max_rows: u16) -> Layout {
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

    let body_budget = max_rows - body_start_row;
    let mut first_item = if projection.models.active {
        selected
    } else {
        projection.window_start.min(match_count - 1)
    };
    if selected < first_item {
        first_item = selected;
    }
    let mut body = measure_browse_body(projection, first_item, body_budget);
    while selected >= first_item + usize::from(body.visible_items) && first_item < selected {
        first_item += 1;
        body = measure_browse_body(projection, first_item, body_budget);
    }
    if body.visible_items == 0 {
        first_item = selected;
        body = measure_browse_body(projection, first_item, body_budget);
    }

    Layout {
        match_count,
        selected,
        first_item,
        visible_items: body.visible_items,
        body_start_row,
        model_only: projection.models.active && body_budget == 1,
        row_count: body_start_row + body.rows,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Measurement {
    visible_items: u16,
    rows: u16,
}

fn measure_browse_body(projection: &SettingsMenuProjection, first_item: usize, row_budget: u16) -> Measurement {
    let mut result = Measurement::default();
    let mut display_index = first_item;

    while let Some(item) = projection.item_at(display_index) {
        let required = 1_u16;
        if result.rows + required > row_budget {
            break;
        }
        let model_rows = if item.id == SettingId::Model {
            inline_model_row_count(projection).min(row_budget - result.rows - required)
        } else {
            0
        };
        result.rows += required + model_rows;
        result.visible_items += 1;
        display_index += 1;
    }

    if projection.models.active && row_budget == 1 && result.visible_items > 0 {
        result.rows = 1;
    }

    result
}

fn browse_body_row_at(projection: &SettingsMenuProjection, layout: Layout, target: u16) -> BodyRow {
    if layout.model_only {
        return if target == 0 {
            BodyRow::Model { visible_offset: 0 }
        } else {
            BodyRow::None
        };
    }

    let mut row = 0_u16;
    for offset in 0..layout.visible_items {
        let display_index = layout.first_item + usize::from(offset);
        let item = match projection.item_at(display_index) {
            Some(item) => item,
            None => return BodyRow::None,
        };

        if row == target {
            return BodyRow::Item {
                display_index,
                selected: display_index == layout.selected,
            };
        }
        row += 1;

        if item.id == SettingId::Model && projection.models.active {
            let model_count = inline_model_row_count(projection);
            for model_offset in 0..model_count {
                if row == target {
                    return BodyRow::Model {
                        visible_offset: usize::from(model_offset),
                    };
                }
                row += 1;
            }
        }
    }

    BodyRow::None
}

fn compose_browse_header(theme: &RenderTheme, projection: &SettingsMenuProjection, width: u16) -> String {
    let mut wide = String::new();
    append_header_title(theme, &mut wide, projection.filtered_item_count());
    for category in Category::ALL {
        wide.push_str("  ");
        append_category_tab(theme, &mut wide, category, category == projection.category);
    }
    if visible_width_ignoring_ansi(&wide) <= usize::from(width) {
        return clone_clipped_row(&wide, width);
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

fn append_header_title(theme: &RenderTheme, row: &mut String, count: usize) {
    row.push_str(&theme.selected_completion_style);
    let _ = write!(row, "Settings {count}");
    row.push_str(RESET_STYLE);
}

fn append_category_tab(theme: &RenderTheme, row: &mut String, category: Category, active: bool) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(category.label());
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn compose_item_row(
    theme: &RenderTheme,
    snapshot: &Snapshot,
    item: trogonai_harness_config::Item<'_>,
    selected: bool,
    width: u16,
    value_col: usize,
) -> String {
    let mut row = String::new();
    let indent = if width <= 2 { 0 } else { 2 };
    if indent > 0 {
        row.push_str("  ");
    }
    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(&mut row, item.label, value_col.saturating_sub(indent));
    row.push_str(RESET_STYLE);
    append_spaces_to_column(&mut row, value_col);

    let options = option_count(snapshot, item.id);
    if options == 0 {
        row.push_str(&theme.selected_completion_style);
        append_single_line_ellipsized(&mut row, item.value, usize::from(width).saturating_sub(value_col));
        row.push_str(RESET_STYLE);
        return row;
    }

    for option_index in 0..options {
        if option_index > 0 {
            row.push(' ');
            row.push(' ');
        }
        let Some(option) = option_at(snapshot, item.id, option_index) else {
            continue;
        };
        let current = option.value().eq_ignore_ascii_case(item.value);
        row.push_str(if current {
            &theme.selected_completion_style
        } else {
            &theme.dim_style
        });
        let used = visible_width_ignoring_ansi(&row);
        append_single_line_ellipsized(&mut row, option.value(), usize::from(width).saturating_sub(used));
        row.push_str(RESET_STYLE);
        if visible_width_ignoring_ansi(&row) >= usize::from(width) {
            break;
        }
    }

    row
}

fn compose_model_row(
    theme: &RenderTheme,
    projection: &SettingsMenuProjection,
    visible_offset: usize,
    width: u16,
    value_col: usize,
) -> String {
    if projection.models.load_state != ModelMenuLoadState::Ready || projection.models.filtered_item_count() == 0 {
        let label = match projection.models.load_state {
            ModelMenuLoadState::Loading => "Loading models…",
            ModelMenuLoadState::Ready => "No models found",
            ModelMenuLoadState::Failed => "Models unavailable",
        };
        return compose_styled_text(label, width, &theme.dim_style, 4);
    }

    let match_count = projection.models.filtered_item_count();
    let selected = projection.models.selected_index % match_count;
    let visible_count = match_count.min(6);
    let mut window_start = projection.models.window_start;
    if selected < window_start {
        window_start = selected;
    }
    if selected >= window_start + visible_count {
        window_start = selected + 1 - visible_count;
    }
    window_start = window_start.min(match_count - visible_count);
    let display_index = window_start + visible_offset;
    let Some(model) = projection.models.item_at(display_index) else {
        return String::new();
    };

    let mut row = String::new();
    append_spaces_to_column(&mut row, value_col);
    row.push_str(if display_index == selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(
        &mut row,
        model.id.as_str(),
        usize::from(width).saturating_sub(value_col),
    );
    row.push_str(RESET_STYLE);
    row
}

fn value_column(projection: &SettingsMenuProjection, width: u16) -> usize {
    let indent = if width <= 2 { 0 } else { 2 };
    let mut widest_label_width = 0;
    let mut display_index = 0;
    while let Some(item) = projection.item_at(display_index) {
        widest_label_width = widest_label_width.max(visible_width(item.label));
        display_index += 1;
    }
    (indent + widest_label_width + INLINE_PICKER_COLUMN_GAP_WIDTH).min(usize::from(width))
}

fn compose_empty_row(theme: &RenderTheme, width: u16) -> String {
    compose_styled_text("No settings found.", width, &theme.dim_style, 0)
}

fn compose_styled_text(text: &str, width: u16, style: impl AsRef<str>, indent: usize) -> String {
    let mut row = String::new();
    let mut spaces = indent;
    while spaces > 0 && row.len() < usize::from(width) {
        row.push(' ');
        spaces -= 1;
    }
    row.push_str(style.as_ref());
    append_single_line_ellipsized(&mut row, text, usize::from(width).saturating_sub(indent));
    row.push_str(RESET_STYLE);
    row
}

fn clone_clipped_row(text: &str, width: u16) -> String {
    let mut row = String::new();
    append_clipped(&mut row, text, width);
    row.push_str(RESET_STYLE);
    row
}

#[cfg(test)]
mod tests;
