//! Session-resume menu row layout and rendering for the footer band.

use std::path::Path;

use trogonai_harness_session::{
    ActivityAge, LoadState as SessionLoadState, ResumeFailure, SessionListScope, SessionSummary, workspace_path,
};
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};
use trogonai_harness_types::{UnixMillis, Window};

use crate::facade::{RESET_STYLE, RenderTheme};
pub use crate::footer_render_input::SessionMenuProjection;
use crate::row_text::{
    append_clipped, append_single_line_ellipsized, append_single_line_middle_ellipsized, append_spaces_to_column,
};

mod constants;
use constants::{HEADER_ROWS, ITEM_GAP_ROWS, PATH_ROWS, RESUMING_TEXT, ROOMY_TOP_GAP_ROWS, TITLE_ROWS};
pub use constants::{MAX_INLINE_ROWS, MAX_VISIBLE_ITEMS};

/// Row geometry for one session-resume menu paint pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SessionMenuLayout {
    session_count: usize,
    navigation_count: usize,
    selected: usize,
    visible_items: u16,
    visible_session_items: u16,
    first_item_row: u16,
    item_stride: u16,
    load_more_row: Option<u16>,
    feedback_row: Option<u16>,
    feedback_inline: bool,
    row_count: u16,
}

impl Default for SessionMenuLayout {
    fn default() -> Self {
        Self {
            session_count: 0,
            navigation_count: 0,
            selected: 0,
            visible_items: 0,
            visible_session_items: 0,
            first_item_row: HEADER_ROWS,
            item_stride: TITLE_ROWS,
            load_more_row: None,
            feedback_row: None,
            feedback_inline: false,
            row_count: 0,
        }
    }
}

impl SessionMenuLayout {
    fn build(projection: SessionMenuProjection<'_>, row_budget: u16) -> Self {
        if row_budget == 0 {
            return Self::default();
        }

        let session_count = projection.filtered_item_count();
        let navigation_count = projection.navigation_item_count();
        let selected = if navigation_count > 0 {
            projection.selected_index % navigation_count
        } else {
            0
        };

        if projection.load_state != SessionLoadState::Ready || navigation_count == 0 {
            return Self {
                session_count,
                navigation_count,
                selected,
                row_count: row_budget.min(HEADER_ROWS + ROOMY_TOP_GAP_ROWS + 1),
                ..Self::default()
            };
        }
        if row_budget == 1 {
            return Self {
                session_count,
                navigation_count,
                selected,
                row_count: 1,
                ..Self::default()
            };
        }
        if projection.has_selection_feedback() && row_budget == 2 {
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 1,
                visible_session_items: 1,
                first_item_row: 1,
                feedback_inline: true,
                row_count: 2,
                ..Self::default()
            };
        }
        if projection.has_selection_feedback() && row_budget == 3 {
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 1,
                visible_session_items: 1,
                first_item_row: 1,
                feedback_row: Some(2),
                row_count: 3,
                ..Self::default()
            };
        }
        if projection.has_selection_feedback() && projection.has_more && row_budget <= 5 {
            let compact_item_stride = if row_budget == 4 {
                TITLE_ROWS
            } else {
                TITLE_ROWS + PATH_ROWS
            };
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 2,
                visible_session_items: 1,
                first_item_row: 2,
                item_stride: compact_item_stride,
                load_more_row: Some(row_budget - 1),
                feedback_row: Some(1),
                row_count: row_budget,
                ..Self::default()
            };
        }
        if projection.has_more {
            let mut layout = Self::build_paged(session_count, navigation_count, selected, row_budget);
            if projection.has_selection_feedback() {
                layout.feedback_row = Some(1);
            }
            return layout;
        }
        if row_budget == 2 {
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 1,
                visible_session_items: 1,
                first_item_row: 1,
                row_count: 2,
                ..Self::default()
            };
        }
        if row_budget < HEADER_ROWS + ROOMY_TOP_GAP_ROWS + TITLE_ROWS + PATH_ROWS {
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 1,
                visible_session_items: 1,
                first_item_row: 1,
                item_stride: TITLE_ROWS + PATH_ROWS,
                row_count: 3,
                ..Self::default()
            };
        }

        let first_item_row = HEADER_ROWS + ROOMY_TOP_GAP_ROWS;
        let item_stride = TITLE_ROWS + PATH_ROWS + ITEM_GAP_ROWS;
        let item_budget = (row_budget - first_item_row).saturating_add(ITEM_GAP_ROWS) / item_stride;
        let visible_items = u16::try_from(session_count.min(usize::from(item_budget.max(1)))).unwrap_or(u16::MAX);
        Self {
            session_count,
            navigation_count,
            selected,
            visible_items,
            visible_session_items: visible_items,
            first_item_row,
            item_stride,
            feedback_row: projection.has_selection_feedback().then_some(1),
            row_count: first_item_row + visible_items * item_stride - ITEM_GAP_ROWS,
            ..Self::default()
        }
    }

    fn build_paged(session_count: usize, navigation_count: usize, selected: usize, row_budget: u16) -> Self {
        if row_budget == 2 {
            return Self {
                session_count,
                navigation_count,
                selected,
                visible_items: 1,
                first_item_row: 1,
                load_more_row: Some(1),
                row_count: 2,
                ..Self::default()
            };
        }

        let first_item_row = HEADER_ROWS + ROOMY_TOP_GAP_ROWS;
        let item_stride = TITLE_ROWS + PATH_ROWS + ITEM_GAP_ROWS;
        let available_session_rows = row_budget.saturating_sub(first_item_row).saturating_sub(1);
        let session_budget = available_session_rows / item_stride;
        let visible_sessions = u16::try_from(session_count.min(usize::from(session_budget))).unwrap_or(u16::MAX);
        let load_more_row = first_item_row + visible_sessions * item_stride;
        Self {
            session_count,
            navigation_count,
            selected,
            visible_items: visible_sessions.saturating_add(1),
            visible_session_items: visible_sessions,
            first_item_row,
            item_stride,
            load_more_row: Some(load_more_row),
            row_count: row_budget.min(load_more_row.saturating_add(1)),
            ..Self::default()
        }
    }
}

/// Column widths used to align session metadata across visible rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct MetadataColumns {
    workspace: usize,
    age: usize,
    turns: usize,
}

impl MetadataColumns {
    const SEPARATOR_WIDTH: usize = 3;

    #[allow(dead_code)]
    fn total_width(self) -> usize {
        self.workspace + Self::SEPARATOR_WIDTH + self.age + Self::SEPARATOR_WIDTH + self.turns
    }
}

/// Total rows occupied by the session-resume menu.
#[must_use]
pub fn menu_row_count(projection: SessionMenuProjection<'_>, _width: u16, max_rows: u16) -> u16 {
    SessionMenuLayout::build(projection, max_rows).row_count
}

/// Navigation rows visible within one row budget, including load-more when applicable.
#[must_use]
pub fn visible_navigation_items_for_budget(projection: SessionMenuProjection<'_>, row_budget: u16) -> u16 {
    SessionMenuLayout::build(projection, row_budget).visible_items
}

/// Navigation rows the footer paints for the menu on a terminal of `terminal_rows` rows.
///
/// The footer grants the menu at most [`MAX_INLINE_ROWS`], and never the three rows the composer
/// and its divider keep; the picker's selection window has to match what this paints.
#[must_use]
pub fn visible_navigation_items_for_terminal_rows(projection: SessionMenuProjection<'_>, terminal_rows: u16) -> u16 {
    let budget = menu_row_count(projection, u16::MAX, MAX_INLINE_ROWS).min(terminal_rows.saturating_sub(3));
    visible_navigation_items_for_budget(projection, budget)
}

/// Renders one session-resume menu row.
#[must_use]
pub fn compose_session_menu_row(
    theme: &RenderTheme,
    projection: SessionMenuProjection<'_>,
    row_index: u16,
    width: u16,
    row_budget: u16,
) -> String {
    if width == 0 || row_index >= row_budget {
        return String::new();
    }
    if row_index == 0 {
        return compose_header_row(theme, projection, width);
    }

    let layout = SessionMenuLayout::build(projection, row_budget);
    if row_index >= layout.row_count {
        return String::new();
    }
    if layout.feedback_row == Some(row_index) {
        if projection.resuming {
            return compose_feedback_row(&theme.dim_style, RESUMING_TEXT, width);
        }
        let Some(failure) = projection.selection_failure else {
            return String::new();
        };
        return compose_feedback_row(&theme.red_style, selection_failure_text(failure), width);
    }
    if projection.load_state != SessionLoadState::Ready || layout.navigation_count == 0 {
        if row_index < layout.row_count.saturating_sub(1) {
            return String::new();
        }
        return compose_state_row(theme, projection, width);
    }
    if layout.load_more_row == Some(row_index) {
        return compose_load_more_row(
            theme,
            projection.is_load_more_index(layout.selected),
            projection.loading_more,
            width,
        );
    }
    if row_index < layout.first_item_row || layout.visible_session_items == 0 {
        return String::new();
    }
    if layout.item_stride == 0 {
        return String::new();
    }

    let body_offset = row_index - layout.first_item_row;
    let visible_offset = body_offset / layout.item_stride;
    if visible_offset >= layout.visible_session_items {
        return String::new();
    }
    let window_start = session_window_start(projection, layout);
    let display_index = window_start + usize::from(visible_offset);
    let Some(summary) = projection.item_at(display_index) else {
        return String::new();
    };

    let columns = metadata_columns(projection, layout, projection.now_ms);
    if layout.feedback_inline {
        return compose_compact_feedback_title_row(
            theme,
            summary,
            display_index == layout.selected,
            projection.now_ms,
            columns,
            width,
            projection.resuming,
        );
    }
    compose_title_row(
        theme,
        summary,
        display_index == layout.selected,
        projection.now_ms,
        columns,
        width,
    )
}

fn session_window_start(projection: SessionMenuProjection<'_>, layout: SessionMenuLayout) -> usize {
    if layout.session_count == 0 || layout.visible_session_items == 0 {
        return 0;
    }
    if layout.selected >= layout.session_count {
        return layout
            .session_count
            .saturating_sub(usize::from(layout.visible_session_items));
    }
    Window::scrolled_to(
        projection.window_start,
        layout.session_count,
        layout.selected,
        layout.visible_session_items,
    )
    .start()
}

fn compose_header_row(theme: &RenderTheme, projection: SessionMenuProjection<'_>, width: u16) -> String {
    let mut wide = String::new();
    append_header_title(&mut wide, theme, projection.filtered_item_count());
    for scope in [SessionListScope::CurrentWorkspace, SessionListScope::AllWorkspaces] {
        wide.push_str("  ");
        append_scope_tab(&mut wide, theme, scope, scope == projection.scope);
    }
    if visible_width_ignoring_ansi(&wide) <= usize::from(width) {
        return clone_clipped_row(&wide, width);
    }

    let mut compact = String::new();
    append_header_title(&mut compact, theme, projection.filtered_item_count());
    compact.push_str("  ");
    append_scope_tab(&mut compact, theme, projection.scope, true);
    clone_clipped_row(&compact, width)
}

fn append_header_title(row: &mut String, theme: &RenderTheme, count: usize) {
    row.push_str(&theme.selected_completion_style);
    let _ = std::fmt::Write::write_fmt(row, format_args!("Sessions {count}"));
    row.push_str(RESET_STYLE);
}

fn append_scope_tab(row: &mut String, theme: &RenderTheme, scope: SessionListScope, active: bool) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(scope_label(scope));
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn scope_label(scope: SessionListScope) -> &'static str {
    match scope {
        SessionListScope::CurrentWorkspace => "Current workspace",
        SessionListScope::AllWorkspaces => "All workspaces",
    }
}

fn session_workspace_label(summary: &SessionSummary) -> &str {
    let path = workspace_path(summary);
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

fn session_turns_text(history_len: usize) -> String {
    let unit = if history_len == 1 { "turn" } else { "turns" };
    format!("{history_len} {unit}")
}

fn metadata_columns(projection: SessionMenuProjection<'_>, layout: SessionMenuLayout, now_ms: i64) -> MetadataColumns {
    let mut cols = MetadataColumns::default();
    if layout.visible_session_items == 0 {
        return cols;
    }
    let start = session_window_start(projection, layout);
    for offset in 0..layout.visible_session_items {
        let Some(summary) = projection.item_at(start + usize::from(offset)) else {
            continue;
        };
        let age = activity_age_compact_label(summary.updated_at_ms, now_ms);
        let turns = session_turns_text(summary.history_len);
        cols.workspace = cols.workspace.max(visible_width(session_workspace_label(summary)));
        cols.age = cols.age.max(visible_width(&age));
        cols.turns = cols.turns.max(visible_width(&turns));
    }
    cols
}

fn activity_age_compact_label(updated_at_ms: UnixMillis, now_ms: i64) -> String {
    ActivityAge::since(updated_at_ms, UnixMillis::new(now_ms)).compact_label()
}

fn compose_title_row(
    theme: &RenderTheme,
    summary: &SessionSummary,
    selected: bool,
    now_ms: i64,
    columns: MetadataColumns,
    width: u16,
) -> String {
    let mut row = String::new();

    let indent_width = if width <= 4 { 0 } else { 2 };
    if indent_width > 0 {
        row.push_str("  ");
    }

    let age = activity_age_compact_label(summary.updated_at_ms, now_ms);
    let workspace = session_workspace_label(summary);
    let turns = session_turns_text(summary.history_len);
    let workspace_col = columns.workspace.max(visible_width(workspace));
    let age_col = columns.age.max(visible_width(&age));
    let turns_col = columns.turns.max(visible_width(&turns));
    let metadata_width =
        workspace_col + MetadataColumns::SEPARATOR_WIDTH + age_col + MetadataColumns::SEPARATOR_WIDTH + turns_col;

    let prefix_width = visible_width_ignoring_ansi(&row);
    let content_width = usize::from(width).saturating_sub(1);
    let show_metadata = content_width >= prefix_width + 8 + 2 + metadata_width;
    let title_budget = if show_metadata {
        content_width - prefix_width - metadata_width - 2
    } else {
        usize::from(width).saturating_sub(prefix_width)
    };

    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_middle_ellipsized(&mut row, summary.display_title(), title_budget);
    row.push_str(RESET_STYLE);

    if show_metadata {
        append_spaces_to_column(&mut row, content_width - metadata_width);
        row.push_str(if selected {
            &theme.selected_completion_style
        } else {
            &theme.dim_style
        });
        row.push_str(workspace);
        row.extend(std::iter::repeat_n(
            ' ',
            workspace_col.saturating_sub(visible_width(workspace)),
        ));
        row.push_str(" · ");
        row.extend(std::iter::repeat_n(' ', age_col.saturating_sub(visible_width(&age))));
        row.push_str(&age);
        row.push_str(" · ");
        row.push_str(&turns);
        row.push_str(RESET_STYLE);
    }
    row
}

fn compose_load_more_row(theme: &RenderTheme, selected: bool, loading: bool, width: u16) -> String {
    let mut row = String::new();
    let indent_width = if width <= 4 { 0 } else { 2 };
    if indent_width > 0 {
        row.push_str("  ");
    }
    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    let label = if loading {
        "↓ Loading more…"
    } else {
        "↓ Load more"
    };
    append_single_line_ellipsized(&mut row, label, usize::from(width).saturating_sub(indent_width));
    row.push_str(RESET_STYLE);
    row
}

fn compose_state_row(theme: &RenderTheme, projection: SessionMenuProjection<'_>, width: u16) -> String {
    let message = match projection.load_state {
        SessionLoadState::Loading => "Loading sessions…",
        SessionLoadState::Failed => "Unable to load sessions.",
        SessionLoadState::Ready => "No sessions found.",
    };
    let mut row = String::new();
    if width > 4 {
        row.push_str("  ");
    }
    row.push_str(&theme.dim_style);
    append_clipped(&mut row, message, width.saturating_sub(2));
    row.push_str(RESET_STYLE);
    row
}

fn selection_failure_text(failure: ResumeFailure) -> &'static str {
    match failure {
        ResumeFailure::OpenElsewhere => {
            "This session is open in another trogonai. Close it there, then press enter to retry."
        }
        ResumeFailure::BeingUpdated => "This session is being updated. Wait a moment, then press enter to retry.",
        ResumeFailure::Unavailable => "Unable to resume this session.",
    }
}

/// The row under the chosen session saying it is opening or why it could not be.
fn compose_feedback_row(style: &str, message: &str, width: u16) -> String {
    let mut row = String::new();
    let indent_width = if width > 4 { 2 } else { 0 };
    if indent_width > 0 {
        row.push_str("  ");
    }
    row.push_str(style);
    append_single_line_ellipsized(&mut row, message, usize::from(width).saturating_sub(indent_width));
    row.push_str(RESET_STYLE);
    row
}

fn compose_compact_feedback_title_row(
    theme: &RenderTheme,
    summary: &SessionSummary,
    selected: bool,
    now_ms: i64,
    columns: MetadataColumns,
    width: u16,
    resuming: bool,
) -> String {
    let (suffix, style) = if resuming {
        (" · opening…", &theme.dim_style)
    } else {
        (" · retry", &theme.red_style)
    };
    let suffix_width = width.min(u16::try_from(visible_width(suffix)).unwrap_or(u16::MAX));
    let mut row = compose_title_row(
        theme,
        summary,
        selected,
        now_ms,
        columns,
        width.saturating_sub(suffix_width),
    );
    row.push_str(style);
    append_clipped(&mut row, suffix, suffix_width);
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
