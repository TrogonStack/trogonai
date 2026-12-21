//! Compact status-line, usage, and workspace menu presentation.

use trogonai_harness_config::{STATUSLINE_CHOICES, SettingId, Snapshot as SettingsSnapshot, option_at, option_count};
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_text::terminal::visible_width_when_escaped;
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};
use trogonai_harness_workspace::{AdditionalDirectory, DirectoryMenu, MAX_ADDITIONAL_DIRECTORIES};

use crate::facade::{RESET_STYLE, RenderTheme};
use crate::footer_render_input::{CompactCommandMenuProjection, UsageMenuProjection, WorkspaceMenuProjection};
use crate::footer_usage;
use crate::row_text::{append_clipped, append_single_line_ellipsized, append_spaces_to_column};

mod constants;
use constants::{COLUMN_GAP, SETTINGS_ROW_OFFSET, WORKSPACE_PINNED_ROWS};

#[derive(Clone, Copy)]
struct ChoiceView<'a> {
    label: &'static str,
    setting: SettingId,
    snapshot: &'a SettingsSnapshot,
    selected: bool,
}

/// Returns the complete number of rows desired by a compact command menu.
#[must_use]
pub fn desired_row_count(projection: &CompactCommandMenuProjection<'_>, width: u16) -> u16 {
    let count = match projection {
        CompactCommandMenuProjection::Statusline(_) => SETTINGS_ROW_OFFSET.saturating_add(STATUSLINE_CHOICES.len()),
        CompactCommandMenuProjection::Sandbox(_) => 0,
        CompactCommandMenuProjection::Usage(usage) => footer_usage::desired_row_count(usage),
        CompactCommandMenuProjection::Workspace(workspace) => {
            WORKSPACE_PINNED_ROWS.saturating_add(DirectoryMenu::row_count(workspace.entries))
        }
        CompactCommandMenuProjection::Model(model) => {
            return crate::footer_model_menu::menu_row_count(*model, u16::MAX);
        }
        CompactCommandMenuProjection::Mcp(mcp) => return mcp.row_count(),
        CompactCommandMenuProjection::Panel(panel) => return panel.row_count(),
        CompactCommandMenuProjection::Session(session) => {
            return crate::footer_resume_menu::menu_row_count(
                *session,
                width,
                crate::footer_resume_menu::MAX_INLINE_ROWS,
            );
        }
    };
    u16::try_from(count).unwrap_or(u16::MAX)
}

/// Composes one width-bounded, single-line compact command-menu row.
#[must_use]
pub fn compose_compact_command_menu_row(
    theme: &RenderTheme,
    projection: &CompactCommandMenuProjection<'_>,
    row_index: u16,
    visible_rows: u16,
    width: u16,
) -> String {
    if width == 0 || row_index >= visible_rows {
        return String::new();
    }
    match projection {
        CompactCommandMenuProjection::Statusline(_) => {
            compose_settings_row(theme, projection, row_index, visible_rows, width)
        }
        CompactCommandMenuProjection::Sandbox(_) => String::new(),
        CompactCommandMenuProjection::Usage(usage) => {
            footer_usage::compose_row(theme, usage, row_index, visible_rows, width)
        }
        CompactCommandMenuProjection::Workspace(workspace) => {
            compose_workspace_row(theme, workspace, row_index, visible_rows, width)
        }
        CompactCommandMenuProjection::Model(model) => {
            crate::footer_model_menu::compose_model_menu_row(theme, *model, row_index, width, visible_rows)
        }
        CompactCommandMenuProjection::Mcp(mcp) => mcp.rows.get(usize::from(row_index)).cloned().unwrap_or_default(),
        CompactCommandMenuProjection::Panel(panel) => {
            crate::footer_info_panel::compose_panel_row(theme, panel, row_index, visible_rows, width)
        }
        CompactCommandMenuProjection::Session(session) => {
            crate::footer_resume_menu::compose_session_menu_row(theme, *session, row_index, width, visible_rows)
        }
    }
}

/// Returns how many model rows fit in the visible usage menu area.
#[must_use]
pub fn usage_visible_model_items(projection: &UsageMenuProjection<'_>, visible_rows: u16) -> u16 {
    u16::try_from(footer_usage::visible_model_items(projection, visible_rows)).unwrap_or(u16::MAX)
}

fn compose_settings_row(
    theme: &RenderTheme,
    projection: &CompactCommandMenuProjection<'_>,
    row_index: u16,
    visible_rows: u16,
    width: u16,
) -> String {
    let CompactCommandMenuProjection::Statusline(statusline) = projection else {
        return String::new();
    };
    let choice_count = STATUSLINE_CHOICES.len();
    if choice_count == 0 {
        return String::new();
    }
    let selected = statusline.selected_index % choice_count;
    if visible_rows == 1 {
        return choice_view(projection, selected).map_or_else(String::new, |choice| {
            compose_choice_row(theme, choice, statusline_value_column(width), width)
        });
    }
    if row_index == 0 {
        return compose_styled_row("Status line", width, &theme.selected_completion_style);
    }
    let first_choice_row = if visible_rows == 2 { 1 } else { SETTINGS_ROW_OFFSET };
    if usize::from(row_index) < first_choice_row {
        return String::new();
    }
    let visible_choices = (usize::from(visible_rows).saturating_sub(first_choice_row)).min(choice_count);
    let window_start = selected
        .saturating_sub(visible_choices.saturating_sub(1))
        .min(choice_count.saturating_sub(visible_choices));
    let choice_index = window_start.saturating_add(usize::from(row_index).saturating_sub(first_choice_row));
    choice_view(projection, choice_index).map_or_else(String::new, |choice| {
        compose_choice_row(theme, choice, statusline_value_column(width), width)
    })
}

fn choice_view<'a>(projection: &'a CompactCommandMenuProjection<'_>, choice_index: usize) -> Option<ChoiceView<'a>> {
    match projection {
        CompactCommandMenuProjection::Statusline(statusline) => {
            let choice = STATUSLINE_CHOICES.get(choice_index)?;
            Some(ChoiceView {
                label: choice.label,
                setting: choice.setting,
                snapshot: &statusline.snapshot,
                selected: choice_index == statusline.selected_index % STATUSLINE_CHOICES.len(),
            })
        }
        CompactCommandMenuProjection::Sandbox(_)
        | CompactCommandMenuProjection::Usage(_)
        | CompactCommandMenuProjection::Workspace(_)
        | CompactCommandMenuProjection::Model(_)
        | CompactCommandMenuProjection::Mcp(_)
        | CompactCommandMenuProjection::Panel(_)
        | CompactCommandMenuProjection::Session(_) => None,
    }
}

fn compose_workspace_row(
    theme: &RenderTheme,
    projection: &WorkspaceMenuProjection<'_>,
    row_index: u16,
    visible_rows: u16,
    width: u16,
) -> String {
    if usize::from(visible_rows) < WORKSPACE_PINNED_ROWS + 1 {
        let header_rows = u16::from(visible_rows > 1);
        if header_rows == 1 && row_index == 0 {
            return compose_styled_row("Workspace", width, &theme.selected_completion_style);
        }
        if row_index < header_rows {
            return String::new();
        }
        return compose_workspace_choice_row(
            theme,
            projection,
            row_index - header_rows,
            visible_rows - header_rows,
            width,
        );
    }
    match row_index {
        0 => compose_styled_row("Workspace", width, &theme.selected_completion_style),
        1 | 4 => String::new(),
        2 => {
            let safe = TerminalSafe::encode(projection.primary_directory.as_bytes(), usize::MAX);
            compose_label_value_row(
                theme,
                "Primary",
                safe.as_str(),
                workspace_summary_value_column(width),
                width,
            )
        }
        3 => {
            let count = if projection.saved_suppressed {
                format!(
                    "{} / {} · Saved roots suppressed",
                    projection.entries.len(),
                    MAX_ADDITIONAL_DIRECTORIES
                )
            } else {
                format!("{} / {}", projection.entries.len(), MAX_ADDITIONAL_DIRECTORIES)
            };
            compose_label_value_row(
                theme,
                "Additional directories",
                &count,
                workspace_summary_value_column(width),
                width,
            )
        }
        _ => compose_workspace_choice_row(
            theme,
            projection,
            row_index - u16::try_from(WORKSPACE_PINNED_ROWS).unwrap_or(u16::MAX),
            visible_rows - u16::try_from(WORKSPACE_PINNED_ROWS).unwrap_or(u16::MAX),
            width,
        ),
    }
}

fn compose_workspace_choice_row(
    theme: &RenderTheme,
    projection: &WorkspaceMenuProjection<'_>,
    display_row: u16,
    choice_rows_value: u16,
    width: u16,
) -> String {
    let row_count = DirectoryMenu::row_count(projection.entries);
    let choice_rows = usize::from(choice_rows_value);
    if choice_rows == 0 {
        return String::new();
    }
    let selected = projection.selected_row;
    let max_start = row_count.saturating_sub(choice_rows);
    let window_start = selected.saturating_sub(choice_rows.saturating_sub(1)).min(max_start);
    let choice_index = window_start.saturating_add(usize::from(display_row));
    if choice_index >= row_count {
        return String::new();
    }
    let info_column = workspace_action_info_column(projection, width);
    if choice_index == 0 {
        return compose_workspace_action_row(
            theme,
            "Add directory…",
            "Grant access to another directory",
            choice_index == selected,
            info_column,
            width,
        );
    }
    if choice_index <= projection.entries.len() {
        let entry = &projection.entries[choice_index - 1];
        let path = entry.path().to_string_lossy();
        let safe_path = TerminalSafe::encode(path.as_bytes(), usize::MAX);
        return compose_workspace_action_row(
            theme,
            safe_path.as_str(),
            &format_workspace_entry_status(entry, projection.saved_suppressed),
            entry.is_saved() && choice_index == selected,
            info_column,
            width,
        );
    }
    compose_workspace_action_row(
        theme,
        "Clear saved directories",
        "Remove every saved additional directory",
        choice_index == selected,
        info_column,
        width,
    )
}

fn format_workspace_entry_status(entry: &AdditionalDirectory, saved_suppressed: bool) -> String {
    let availability = if !entry.is_available() {
        "Unavailable"
    } else if entry.is_active(saved_suppressed) {
        "Active"
    } else {
        "Inactive"
    };
    let source = match (entry.is_saved(), entry.is_from_command_line()) {
        (true, true) => "Saved + launch",
        (true, false) => "Saved",
        (false, true) => "Launch only",
        (false, false) => "Session",
    };
    format!("{availability} · {source}")
}

fn compose_workspace_action_row(
    theme: &RenderTheme,
    label: &str,
    info: &str,
    selected: bool,
    info_column: Option<usize>,
    width: u16,
) -> String {
    let mut row = String::new();
    row.push_str(if selected {
        &theme.system_notice_label_style
    } else {
        &theme.dim_style
    });
    append_clipped(&mut row, if selected { "❯ " } else { "  " }, width);
    let used_prefix = visible_width_ignoring_ansi(&row);
    let total_width = usize::from(width);
    if used_prefix >= total_width {
        row.push_str(RESET_STYLE);
        return row;
    }
    let Some(info_start) = info_column else {
        append_single_line_ellipsized(&mut row, label, total_width - used_prefix);
        row.push_str(RESET_STYLE);
        return row;
    };
    if info_start <= used_prefix.saturating_add(2) {
        append_single_line_ellipsized(&mut row, label, total_width - used_prefix);
        row.push_str(RESET_STYLE);
        return row;
    }
    append_single_line_ellipsized(
        &mut row,
        label,
        info_start.saturating_sub(used_prefix).saturating_sub(1),
    );
    row.push_str(RESET_STYLE);
    let used = visible_width_ignoring_ansi(&row);
    if used >= info_start {
        return row;
    }
    row.extend(std::iter::repeat_n(' ', info_start - used));
    row.push_str(&theme.dim_style);
    append_single_line_ellipsized(&mut row, info, total_width - info_start);
    row.push_str(RESET_STYLE);
    row
}

fn workspace_action_info_column(projection: &WorkspaceMenuProjection<'_>, width: u16) -> Option<usize> {
    let indent = if width <= 2 { 0 } else { 2 };
    let content_width = usize::from(width);
    let mut longest_label = visible_width("Add directory…").max(visible_width("Clear saved directories"));
    let mut widest_info = visible_width("Grant access to another directory")
        .max(visible_width("Remove every saved additional directory"));
    for entry in projection.entries {
        longest_label = longest_label.max(visible_width_when_escaped(entry.path().as_os_str().as_encoded_bytes()));
        widest_info = widest_info.max(visible_width(&format_workspace_entry_status(
            entry,
            projection.saved_suppressed,
        )));
    }
    if content_width < indent + 8 + COLUMN_GAP + widest_info {
        return None;
    }
    Some((indent + longest_label + COLUMN_GAP).min(content_width.saturating_sub(widest_info)))
}

fn workspace_summary_value_column(width: u16) -> usize {
    let indent = if width <= 2 { 0 } else { 2 };
    let longest_label = visible_width("Additional directories");
    (indent + longest_label + COLUMN_GAP).min(usize::from(width))
}

fn statusline_value_column(width: u16) -> usize {
    let indent = if width <= 2 { 0 } else { 2 };
    let widest_label = STATUSLINE_CHOICES
        .iter()
        .map(|choice| visible_width(choice.label))
        .max()
        .unwrap_or(0);
    (indent + widest_label + COLUMN_GAP).min(usize::from(width))
}

fn compose_styled_row(text: &str, width: u16, style: impl AsRef<str>) -> String {
    let mut row = String::from(style.as_ref());
    append_single_line_ellipsized(&mut row, text, usize::from(width));
    row.push_str(RESET_STYLE);
    row
}

fn compose_label_value_row(theme: &RenderTheme, label: &str, value: &str, value_column: usize, width: u16) -> String {
    let total_width = usize::from(width);
    if total_width == 0 {
        return String::new();
    }
    let mut row = String::from(&theme.system_notice_label_style);
    append_clipped(&mut row, "  ", width);
    let prefix_used = visible_width_ignoring_ansi(&row);
    let target = value_column.max(prefix_used.saturating_add(2)).min(total_width);
    append_single_line_ellipsized(&mut row, label, target.saturating_sub(prefix_used).saturating_sub(1));
    row.push_str(RESET_STYLE);
    let used = visible_width_ignoring_ansi(&row);
    if used >= total_width {
        return row;
    }
    let actual_target = target.max(used.saturating_add(1));
    if actual_target >= total_width {
        return row;
    }
    row.extend(std::iter::repeat_n(' ', actual_target - used));
    row.push_str(&theme.dim_style);
    append_single_line_ellipsized(&mut row, value, total_width - actual_target);
    row.push_str(RESET_STYLE);
    row
}

fn compose_choice_row(theme: &RenderTheme, choice: ChoiceView<'_>, value_col: usize, width: u16) -> String {
    let mut row = String::new();
    let indent = if width <= 2 { 0 } else { 2 };
    if indent > 0 {
        row.push_str("  ");
    }
    row.push_str(if choice.selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(
        &mut row,
        choice.label,
        value_col.saturating_sub(indent).saturating_sub(2),
    );
    row.push_str(RESET_STYLE);
    append_spaces_to_column(&mut row, value_col);
    for option_index in 0..option_count(choice.snapshot, choice.setting) {
        let before_option = visible_width_ignoring_ansi(&row);
        if before_option >= usize::from(width) {
            break;
        }
        if option_index > 0 {
            row.extend(std::iter::repeat_n(' ', 2.min(usize::from(width) - before_option)));
        }
        let Some(option) = option_at(choice.snapshot, choice.setting, option_index) else {
            continue;
        };
        let current = option
            .value()
            .eq_ignore_ascii_case(choice.snapshot.value(choice.setting));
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

#[cfg(test)]
mod tests;
