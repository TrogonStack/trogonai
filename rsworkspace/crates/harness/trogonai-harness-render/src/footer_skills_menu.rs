//! Skills-menu row layout and rendering for the footer band and catalog screen.

use thiserror::Error;
use trogonai_harness_skills::contract::SkillSource;
use trogonai_harness_skills::{MenuView, Skill, SourceFilter};
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};
use trogonai_harness_types::Window;

use crate::facade::{RESET_STYLE, RenderTheme};
pub use crate::footer_render_input::SkillsMenuProjection;
use crate::row_text::{append_clipped, append_single_line_ellipsized, append_spaces_to_column};

mod constants;
use constants::{
    DESCRIPTION_ROWS, HEADER_ROWS, INLINE_PICKER_COLUMN_GAP_WIDTH, ITEM_GAP_ROWS, ROOMY_TOP_GAP_ROWS, TITLE_ROWS,
};

/// Why [`prepare_skills_menu`] refused to build a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PrepareSkillsMenuError {
    /// The filtered catalog changed while the visible window was being filled.
    #[error("skills menu projection is inconsistent with the filtered catalog")]
    InconsistentProjection,
}

/// Row geometry for one skills-menu paint pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SkillsMenuLayout {
    match_count: usize,
    selected: usize,
    visible_items: u16,
    show_header: bool,
    first_item_row: u16,
    description_row_count: u16,
    item_stride: u16,
    row_count: u16,
}

impl Default for SkillsMenuLayout {
    fn default() -> Self {
        Self {
            match_count: 0,
            selected: 0,
            visible_items: 0,
            show_header: true,
            first_item_row: HEADER_ROWS,
            description_row_count: 0,
            item_stride: TITLE_ROWS,
            row_count: 0,
        }
    }
}

impl SkillsMenuLayout {
    fn build(match_count: usize, selected_index: usize, row_budget: u16) -> Self {
        if row_budget == 0 {
            return Self::default();
        }

        let selected = if match_count > 0 {
            selected_index % match_count
        } else {
            0
        };
        if match_count == 0 {
            return Self {
                row_count: row_budget.min(HEADER_ROWS + ROOMY_TOP_GAP_ROWS + 1),
                ..Self::default()
            };
        }

        if row_budget == 1 {
            return Self {
                match_count,
                selected,
                row_count: 1,
                ..Self::default()
            };
        }
        if row_budget == 2 {
            return Self {
                match_count,
                selected,
                visible_items: 1,
                first_item_row: 1,
                row_count: 2,
                ..Self::default()
            };
        }
        if row_budget < HEADER_ROWS + ROOMY_TOP_GAP_ROWS + TITLE_ROWS + DESCRIPTION_ROWS {
            return Self {
                match_count,
                selected,
                visible_items: 1,
                show_header: true,
                first_item_row: 1,
                description_row_count: 1,
                item_stride: TITLE_ROWS + DESCRIPTION_ROWS,
                row_count: 3,
            };
        }

        let first_item_row = HEADER_ROWS + ROOMY_TOP_GAP_ROWS;
        let item_stride = TITLE_ROWS + DESCRIPTION_ROWS + ITEM_GAP_ROWS;
        let item_budget = (row_budget - first_item_row).saturating_add(ITEM_GAP_ROWS) / item_stride;
        let visible_items = u16::try_from(match_count.min(usize::from(item_budget.max(1)))).unwrap_or(u16::MAX);
        Self {
            match_count,
            selected,
            visible_items,
            show_header: true,
            first_item_row,
            description_row_count: DESCRIPTION_ROWS,
            item_stride,
            row_count: first_item_row + visible_items * item_stride - ITEM_GAP_ROWS,
        }
    }

    fn build_inline(match_count: usize, selected_index: usize, row_budget: u16) -> Self {
        if row_budget == 0 {
            return Self::default();
        }

        let selected = if match_count > 0 {
            selected_index % match_count
        } else {
            0
        };
        if match_count == 0 {
            if row_budget < HEADER_ROWS + ROOMY_TOP_GAP_ROWS + 1 {
                return Self {
                    show_header: false,
                    first_item_row: 0,
                    row_count: 1,
                    ..Self::default()
                };
            }
            return Self {
                first_item_row: HEADER_ROWS + ROOMY_TOP_GAP_ROWS,
                row_count: HEADER_ROWS + ROOMY_TOP_GAP_ROWS + 1,
                ..Self::default()
            };
        }

        if row_budget <= 2 {
            let visible_items = u16::try_from(match_count.min(usize::from(row_budget))).unwrap_or(u16::MAX);
            return Self {
                match_count,
                selected,
                visible_items,
                show_header: false,
                first_item_row: 0,
                description_row_count: 0,
                row_count: visible_items,
                item_stride: 1,
            };
        }

        let first_item_row = HEADER_ROWS + ROOMY_TOP_GAP_ROWS;
        let visible_items =
            u16::try_from(match_count.min(usize::from(row_budget.saturating_sub(first_item_row)))).unwrap_or(u16::MAX);
        Self {
            match_count,
            selected,
            visible_items,
            show_header: true,
            first_item_row,
            description_row_count: 0,
            item_stride: 1,
            row_count: first_item_row.saturating_add(visible_items),
        }
    }
}

/// Prepared skills-menu rows and the visible skill window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSkillsMenu<'a> {
    /// Row geometry for this paint pass.
    layout: SkillsMenuLayout,
    /// Active source tab.
    pub source_filter: SourceFilter,
    /// Whether the catalog itself is empty.
    pub catalog_empty: bool,
    /// First visible display index in the filtered list.
    pub window_start: usize,
    /// Skills shown in the current window.
    pub visible_skills: Vec<&'a Skill>,
    /// Widest matching skill name when inline columns are aligned.
    pub inline_name_column_width: Option<usize>,
    /// Widest source-scope label across [`Self::visible_skills`].
    pub scope_column_width: usize,
}

impl<'a> PreparedSkillsMenu<'a> {
    /// Total rows occupied by this menu.
    #[must_use]
    pub fn row_count(&self) -> u16 {
        self.layout.row_count
    }

    /// Skill at one offset within the visible window.
    #[must_use]
    pub fn skill_at_visible_offset(&self, visible_offset: usize) -> Option<&'a Skill> {
        if visible_offset >= usize::from(self.layout.visible_items) {
            return None;
        }
        self.visible_skills.get(visible_offset).copied()
    }
}

/// Builds the visible skills window for one row budget.
pub fn prepare_skills_menu<'a>(
    projection: SkillsMenuProjection<'a>,
    row_budget: u16,
) -> Result<PreparedSkillsMenu<'a>, PrepareSkillsMenuError> {
    let match_count = visible_skill_count(projection);
    let layout = SkillsMenuLayout::build(match_count, projection.selected_index, row_budget);
    prepare_skills_menu_with_layout(projection, layout, false)
}

/// Builds an inline skills window for one row budget.
pub fn prepare_inline_skills_menu<'a>(
    projection: SkillsMenuProjection<'a>,
    row_budget: u16,
) -> Result<PreparedSkillsMenu<'a>, PrepareSkillsMenuError> {
    let match_count = visible_skill_count(projection);
    let layout = SkillsMenuLayout::build_inline(match_count, projection.selected_index, row_budget);
    prepare_skills_menu_with_layout(projection, layout, true)
}

fn prepare_skills_menu_with_layout<'a>(
    projection: SkillsMenuProjection<'a>,
    layout: SkillsMenuLayout,
    inline_mode: bool,
) -> Result<PreparedSkillsMenu<'a>, PrepareSkillsMenuError> {
    let window = Window::scrolled_to(
        projection.window_start,
        layout.match_count,
        layout.selected,
        layout.visible_items,
    );
    let window_start = window.start();

    let visible_skills = if layout.visible_items > 0 {
        let skills: Vec<_> = MenuView::new(projection.items, projection.source_filter, projection.query)
            .skills_from(window_start)
            .take(usize::from(layout.visible_items))
            .collect();
        if skills.len() != usize::from(layout.visible_items) {
            return Err(PrepareSkillsMenuError::InconsistentProjection);
        }
        skills
    } else {
        Vec::new()
    };

    Ok(PreparedSkillsMenu {
        layout,
        source_filter: projection.source_filter,
        catalog_empty: projection.items.is_empty(),
        window_start,
        inline_name_column_width: inline_mode.then(|| matching_name_column_width(projection)),
        scope_column_width: scope_column_width(&visible_skills),
        visible_skills,
    })
}

/// Selectable skill rows visible within one row budget.
#[must_use]
pub fn visible_navigation_rows_for_budget(projection: SkillsMenuProjection<'_>, row_budget: u16) -> u16 {
    SkillsMenuLayout::build(visible_skill_count(projection), projection.selected_index, row_budget).visible_items
}

/// Selectable inline skill rows visible within one row budget.
#[must_use]
pub fn inline_visible_navigation_rows_for_budget(projection: SkillsMenuProjection<'_>, row_budget: u16) -> u16 {
    SkillsMenuLayout::build_inline(visible_skill_count(projection), projection.selected_index, row_budget).visible_items
}

/// Renders one skills-menu row.
#[must_use]
pub fn compose_skills_menu_row(
    theme: &RenderTheme,
    prepared: &PreparedSkillsMenu<'_>,
    row_index: u16,
    width: u16,
) -> String {
    if width == 0 || row_index >= prepared.layout.row_count {
        return String::new();
    }
    if prepared.layout.show_header && row_index == 0 {
        return compose_header_row(theme, prepared.layout.match_count, prepared.source_filter, width);
    }

    let layout = prepared.layout;
    if layout.match_count == 0 {
        if row_index < layout.row_count.saturating_sub(1) {
            return String::new();
        }
        return compose_empty_row(theme, prepared.catalog_empty, prepared.source_filter, width);
    }
    if row_index < layout.first_item_row {
        return String::new();
    }

    let body_offset = row_index - layout.first_item_row;
    let visible_offset = body_offset / layout.item_stride;
    if visible_offset >= layout.visible_items {
        return String::new();
    }

    let Some(skill) = prepared.visible_skills.get(usize::from(visible_offset)) else {
        return String::new();
    };
    let display_index = prepared.window_start + usize::from(visible_offset);

    compose_skill_title_row(
        theme,
        skill,
        display_index == layout.selected,
        prepared.inline_name_column_width,
        prepared.scope_column_width,
        width,
    )
}

fn matching_name_column_width(projection: SkillsMenuProjection<'_>) -> usize {
    let skills = projection.items;
    MenuView::new(skills, projection.source_filter, projection.query)
        .map(|entry| visible_width(skills[entry.actual_index].name().as_str()))
        .max()
        .unwrap_or(0)
}

fn scope_column_width(visible_skills: &[&Skill]) -> usize {
    visible_skills
        .iter()
        .map(|skill| visible_width(skill_source_scope_label(skill.source())))
        .max()
        .unwrap_or(0)
}

fn compose_header_row(theme: &RenderTheme, match_count: usize, source_filter: SourceFilter, width: u16) -> String {
    let mut wide = String::new();
    append_header_title(&mut wide, theme, match_count);
    for filter in SourceFilter::ALL {
        wide.push_str("  ");
        append_source_tab(&mut wide, theme, filter, filter == source_filter);
    }
    if visible_width_ignoring_ansi(&wide) <= usize::from(width) {
        return clone_clipped_row(theme, &wide, width);
    }

    let mut compact = String::new();
    append_header_title(&mut compact, theme, match_count);
    compact.push_str("    ");
    compact.push_str(&theme.dim_style);
    compact.push_str("Source ");
    compact.push_str(RESET_STYLE);
    append_source_tab(&mut compact, theme, source_filter, true);
    if visible_width_ignoring_ansi(&compact) <= usize::from(width) {
        return clone_clipped_row(theme, &compact, width);
    }

    compact.clear();
    append_header_title(&mut compact, theme, match_count);
    compact.push_str("  ");
    append_source_tab(&mut compact, theme, source_filter, true);
    if visible_width_ignoring_ansi(&compact) <= usize::from(width) {
        return clone_clipped_row(theme, &compact, width);
    }

    compact.clear();
    append_source_tab(&mut compact, theme, source_filter, true);
    clone_clipped_row(theme, &compact, width)
}

fn append_header_title(row: &mut String, theme: &RenderTheme, count: usize) {
    row.push_str(&theme.selected_completion_style);
    let _ = std::fmt::Write::write_fmt(row, format_args!("Skills {count}"));
    row.push_str(RESET_STYLE);
}

fn append_source_tab(row: &mut String, theme: &RenderTheme, filter: SourceFilter, active: bool) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(filter.label());
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn compose_skill_title_row(
    theme: &RenderTheme,
    skill: &Skill,
    selected: bool,
    inline_name_width: Option<usize>,
    scope_col: usize,
    width: u16,
) -> String {
    let mut row = String::new();

    let indent_width = if width <= 4 { 0 } else { 2 };
    if indent_width > 0 {
        row.push_str("  ");
    }

    let scope = skill_source_scope_label(skill.source());
    let scope_width = scope_col.max(visible_width(scope));
    let prefix_width = visible_width_ignoring_ansi(&row);
    let content_width = usize::from(width).saturating_sub(1);
    let show_scope = if let Some(name_col) = inline_name_width {
        scope_width > 0 && content_width >= prefix_width + name_col + INLINE_PICKER_COLUMN_GAP_WIDTH + scope_width
    } else {
        scope_width > 0 && content_width >= prefix_width + 8 + 2 + scope_width
    };
    let name_budget = if !show_scope {
        usize::from(width).saturating_sub(prefix_width)
    } else if let Some(name_col) = inline_name_width {
        name_col
    } else {
        content_width - prefix_width - scope_width - 2
    };

    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(&mut row, skill.name().as_str(), name_budget);

    if show_scope {
        let scope_start = if let Some(name_col) = inline_name_width {
            prefix_width + name_col + INLINE_PICKER_COLUMN_GAP_WIDTH
        } else {
            content_width - scope_width
        };
        append_spaces_to_column(&mut row, scope_start);
        row.push_str(scope);
    }
    row.push_str(RESET_STYLE);
    row
}

fn compose_empty_row(theme: &RenderTheme, catalog_empty: bool, source_filter: SourceFilter, width: u16) -> String {
    let mut row = String::new();
    row.push_str(&theme.dim_style);
    let text = if catalog_empty {
        "No skills available."
    } else if source_filter == SourceFilter::All {
        "No skills found."
    } else {
        &format!("No {} skills found.", source_filter.label())
    };
    append_single_line_ellipsized(&mut row, text, usize::from(width));
    row.push_str(RESET_STYLE);
    row
}

fn skill_source_scope_label(source: SkillSource) -> &'static str {
    match source {
        SkillSource::GlobalTrogonai => "Trogonai · Global",
        SkillSource::WorkspaceTrogonai | SkillSource::WorkspaceShared => "Trogonai · Workspace",
        SkillSource::WorkspaceOpencode => "OpenCode · Workspace",
        SkillSource::GlobalOpencode => "OpenCode · Global",
        SkillSource::WorkspaceCodex => "Codex · Workspace",
        SkillSource::GlobalCodex => "Codex · Global",
        SkillSource::WorkspaceClaude => "Claude · Workspace",
        SkillSource::GlobalClaude => "Claude · Global",
        SkillSource::WorkspaceAgents => "Agents · Workspace",
        SkillSource::GlobalAgents => "Agents · Global",
        SkillSource::WorkspaceClaw => "Claw · Workspace",
        SkillSource::GlobalClaw => "Claw · Global",
    }
}

fn clone_clipped_row(_theme: &RenderTheme, text: &str, width: u16) -> String {
    let mut row = String::new();
    append_clipped(&mut row, text, width);
    row.push_str(RESET_STYLE);
    row
}

fn visible_skill_count(projection: SkillsMenuProjection<'_>) -> usize {
    MenuView::new(projection.items, projection.source_filter, projection.query).count()
}

#[cfg(test)]
mod tests;
