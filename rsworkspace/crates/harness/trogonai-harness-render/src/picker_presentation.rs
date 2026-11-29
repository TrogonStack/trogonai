//! Presentation helpers shared by footer pickers.

use trogonai_harness_auth::{PickerStage, PickerView, STORED_KEY_BACKEND_LABEL, SignInSnapshot, SignInState};
use trogonai_harness_commands::{
    SlashRegistry, arg_completion_anchor, nth_slash_completion, nth_slash_completion_category,
    nth_slash_completion_description, nth_slash_completion_label, slash_completion_count,
};
use trogonai_harness_input::{ModelPickerStage, ProviderPickerStage};
use trogonai_harness_skills::{MenuView, Skill, SourceFilter};
use trogonai_harness_text::width::{
    display_unit_at, prefix_by_width, suffix_by_width, visible_width, visible_width_ignoring_ansi,
};
use trogonai_harness_types::Window;
use trogonai_harness_workspace::{CandidateKind, SearchResult};

use crate::facade::{BOLD_STYLE, RESET_STYLE, RenderTheme};
use crate::footer_presentation::{MAX_MODEL_PICKER_ROWS, PickerKind};
use crate::row_text::{append_absolute_column, append_clipped, append_single_line_ellipsized, append_spaces_to_column};

mod constants;
pub use constants::INLINE_PICKER_COLUMN_GAP_WIDTH;
use constants::{
    COMPACT_TEAM_QUERY_PREFIX, MAX_FILE_PICKER_ROWS, MINIMUM_TRANSCRIPT_ROWS, ONBOARDING_NOTE, ONBOARDING_NOTE_LINK,
    PICKER_ANNOTATION_SEPARATOR, TEAM_QUERY_PREFIX,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TeamQueryProjection<'a> {
    prefix: &'a str,
    query: &'a str,
}

impl TeamQueryProjection<'_> {
    fn cursor_column(self, width: u16) -> u16 {
        let content_end = visible_width(self.prefix)
            .saturating_add(visible_width(self.query))
            .saturating_add(1);
        u16::try_from(content_end).unwrap_or(u16::MAX).min(width)
    }
}

/// Layout of the combined slash-command and skill picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlashMenuLayout {
    /// Total rows occupied by the picker.
    pub row_count: u16,
    /// Rows that can hold selectable results.
    pub selectable_rows: u16,
    /// Whether a two-row header is shown.
    pub show_header: bool,
    /// Selected result index.
    pub selected: usize,
    /// Number of command results.
    pub command_count: usize,
    /// Number of command and skill results.
    pub result_count: usize,
    /// Visible result window.
    pub window: Window,
}

/// Column widths used to align slash-menu rows.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SlashMenuColumnWidths {
    /// Widest visible result label.
    pub label: usize,
    /// Widest visible metadata label.
    pub metadata: usize,
}

/// Terminal space available to a footer picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PickerSpace {
    /// Total terminal rows.
    pub terminal_rows: u16,
    /// Rows added by wrapped input.
    pub input_extra: u16,
    /// Rows occupied by a banner.
    pub banner_rows: u16,
}

/// Placement and visibility settings for one slash-menu result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlashMenuRowLayout {
    /// Whether this result is selected.
    pub selected: bool,
    /// Shared column measurements for the visible window.
    pub column_widths: SlashMenuColumnWidths,
    /// Available terminal columns.
    pub width: u16,
    /// Whether source or category metadata is shown.
    pub include_metadata: bool,
}

/// Column placement for legacy completion rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompletionRowLayout {
    /// One-indexed column where the label begins.
    pub start_col: u16,
    /// Width reserved for the widest label.
    pub command_width: usize,
    /// Available terminal columns.
    pub width: u16,
}

/// Inline picker rows available after fixed footer content is reserved.
#[must_use]
pub fn inline_picker_row_budget(terminal_rows: u16, input_extra: u16, banner_rows: u16) -> u16 {
    inline_picker_row_budget_capped(
        terminal_rows,
        input_extra,
        banner_rows,
        MAX_MODEL_PICKER_ROWS.saturating_add(2),
    )
}

/// Inline picker rows available with an explicit row cap.
#[must_use]
pub fn inline_picker_row_budget_capped(
    terminal_rows: u16,
    input_extra: u16,
    banner_rows: u16,
    max_picker_rows: u16,
) -> u16 {
    let fixed_rows = 5_u16.saturating_add(input_extra).saturating_add(banner_rows);
    let minimum_transcript_rows = MINIMUM_TRANSCRIPT_ROWS;
    let available_picker_rows = terminal_rows
        .saturating_sub(fixed_rows)
        .saturating_sub(minimum_transcript_rows);
    max_picker_rows.min(available_picker_rows.max(1))
}

/// Rows needed to present a generic picker result count.
#[must_use]
pub fn picker_row_count(completion_count: usize) -> u16 {
    if completion_count == 0 {
        1
    } else {
        u16::try_from(completion_count)
            .unwrap_or(u16::MAX)
            .min(MAX_MODEL_PICKER_ROWS)
    }
}

/// Picker rows available after fixed footer content is reserved.
#[must_use]
pub fn active_list_picker_reserved_rows(terminal_rows: u16, input_extra: u16, banner_rows: u16) -> u16 {
    let fixed_rows = 5_u16.saturating_add(input_extra).saturating_add(banner_rows);
    let available_rows = terminal_rows.saturating_sub(fixed_rows);
    if available_rows == 0 {
        1
    } else {
        available_rows.min(MAX_MODEL_PICKER_ROWS)
    }
}

/// Rows the file picker reserves, taller than other pickers when the terminal
/// still leaves room for the transcript.
#[must_use]
pub fn file_picker_reserved_rows(terminal_rows: u16, input_extra: u16, banner_rows: u16) -> u16 {
    let fixed_rows = 5_u16.saturating_add(input_extra).saturating_add(banner_rows);
    let roomy_rows = terminal_rows
        .saturating_sub(fixed_rows)
        .saturating_sub(MINIMUM_TRANSCRIPT_ROWS)
        .min(MAX_FILE_PICKER_ROWS);
    active_list_picker_reserved_rows(terminal_rows, input_extra, banner_rows).max(roomy_rows)
}

/// Centers a picker window around its selection.
#[must_use]
pub fn picker_window(count: usize, selected: usize, max_rows: u16) -> Window {
    Window::centered(count, selected, max_rows)
}

/// Places the selection at the lower edge before scrolling.
#[must_use]
pub fn edge_scroll_picker_window(count: usize, selected: usize, max_rows: u16) -> Window {
    Window::at_selection_edge(count, selected, max_rows)
}

/// Restores an edge-scrolled picker from a remembered start.
#[must_use]
pub fn edge_scroll_picker_window_from_start(count: usize, start: usize, max_rows: u16) -> Window {
    Window::from_start(count, start, max_rows)
}

/// Updates a remembered edge-scroll start after selection changes.
#[must_use]
pub fn update_edge_scroll_picker_window_start(
    current_start: usize,
    count: usize,
    selected: usize,
    max_rows: u16,
) -> usize {
    Window::scrolled_to(current_start, count, selected, max_rows).start()
}

/// Cursor column for the team-search query, when that search is active.
#[must_use]
pub fn auth_picker_query_cursor_column(view: &PickerView<'_>, width: u16) -> Option<u16> {
    if view.stage != PickerStage::ChangeTeam || width == 0 {
        return None;
    }
    Some(team_query_projection(view.team_query, width).cursor_column(width))
}

fn team_query_projection<'a>(query: &'a str, width: u16) -> TeamQueryProjection<'a> {
    let available = usize::from(width);
    if query.is_empty() {
        return TeamQueryProjection {
            prefix: prefix_by_width(TEAM_QUERY_PREFIX, available),
            query: "",
        };
    }
    let prefix = if visible_width(TEAM_QUERY_PREFIX) < available {
        TEAM_QUERY_PREFIX
    } else if visible_width(COMPACT_TEAM_QUERY_PREFIX) < available {
        COMPACT_TEAM_QUERY_PREFIX
    } else {
        ""
    };
    TeamQueryProjection {
        prefix,
        query: suffix_by_width(query, available.saturating_sub(visible_width(prefix))),
    }
}

/// Rows needed by the active authentication picker stage.
#[must_use]
pub fn auth_picker_row_count(view: &PickerView<'_>) -> u16 {
    match view.stage {
        PickerStage::SignIn => 7,
        PickerStage::ApiKey => 4,
        PickerStage::Root if view.include_skip => 18,
        PickerStage::Root
        | PickerStage::Connections
        | PickerStage::Provider
        | PickerStage::ChangeTeam
        | PickerStage::SwitchCredential => {
            u16::try_from(1_usize.saturating_add(view.choice_count().max(1))).unwrap_or(u16::MAX)
        }
    }
}

/// Composes one row of the authentication picker.
#[must_use]
pub fn compose_auth_picker_row(
    theme: &RenderTheme,
    view: &PickerView<'_>,
    row_index: u16,
    row_count: u16,
    width: u16,
) -> String {
    match view.stage {
        PickerStage::SignIn => {
            return compose_sign_in_picker_row(theme, &view.sign_in, row_index, width);
        }
        PickerStage::ApiKey => {
            return compose_api_key_picker_row(theme, view.api_key_mask_count, row_index, width);
        }
        PickerStage::Root if view.include_skip => {
            return compose_onboarding_picker_row(theme, view, row_index, row_count, width);
        }
        PickerStage::Root
        | PickerStage::Connections
        | PickerStage::Provider
        | PickerStage::ChangeTeam
        | PickerStage::SwitchCredential => {}
    }

    let mut row = String::new();
    if width == 0 {
        return row;
    }
    let show_header = row_index == 0 && (row_count > 1 || view.stage == PickerStage::ChangeTeam);
    if show_header {
        row.push_str(&theme.dim_style);
        if view.stage == PickerStage::ChangeTeam {
            let projection = team_query_projection(view.team_query, width);
            append_clipped(&mut row, projection.prefix, width);
            let remaining = width.saturating_sub(u16::try_from(visible_width(projection.prefix)).unwrap_or(u16::MAX));
            append_clipped(&mut row, projection.query, remaining);
            row.push_str(RESET_STYLE);
            return row;
        }
        let header = match view.stage {
            PickerStage::Root => "   Setup",
            PickerStage::Connections => "   Connections",
            PickerStage::Provider => "   Model provider",
            PickerStage::SwitchCredential => "   Use this credential",
            PickerStage::SignIn | PickerStage::ApiKey | PickerStage::ChangeTeam => unreachable!(),
        };
        append_clipped(&mut row, header, width);
        row.push_str(RESET_STYLE);
        return row;
    }

    let choice = if row_count == 1 {
        view.selected_choice
    } else if row_index > 0 {
        let window = picker_window(view.choice_count(), view.selected_index(), row_count - 1);
        let choice_index = window.start().saturating_add(usize::from(row_index - 1));
        if choice_index < window.end() {
            view.choice_at(choice_index)
        } else {
            None
        }
    } else {
        None
    };
    let Some(choice) = choice else {
        row.push_str(&theme.dim_style);
        let empty = match view.stage {
            PickerStage::Root | PickerStage::Connections => "",
            PickerStage::Provider => "     No providers available",
            PickerStage::ChangeTeam if view.team_query.is_empty() => "     No Vercel teams available",
            PickerStage::ChangeTeam => "     No matching Vercel teams",
            PickerStage::SwitchCredential => "     No credentials available",
            PickerStage::SignIn | PickerStage::ApiKey => unreachable!(),
        };
        append_clipped(&mut row, empty, width);
        row.push_str(RESET_STYLE);
        return row;
    };

    let selected = view.choice_is_selected(choice);
    let enabled = view.choice_enabled(choice);
    row.push_str(if selected && enabled {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    let marker = if selected { "   › " } else { "     " };
    append_clipped(&mut row, &format!("{marker}{}", view.choice_label(choice)), width);
    let description_col = auth_picker_description_column(view);
    if width >= description_col {
        append_absolute_column(&mut row, description_col);
        append_clipped(&mut row, view.choice_description(choice), width - description_col + 1);
    }
    row.push_str(RESET_STYLE);
    row
}

fn onboarding_projected_row_index(view: &PickerView<'_>, row_index: u16, row_count: u16) -> u16 {
    if row_count >= 18 {
        return row_index;
    }
    let selected_row = 8_u16.saturating_add(u16::try_from(view.selected_index()).unwrap_or(u16::MAX));
    let priority = [
        selected_row,
        11,
        9,
        10,
        8,
        15,
        7,
        12,
        5,
        0,
        2,
        3,
        6,
        13,
        14,
        1,
        4,
        16,
        17,
    ];
    let included = &priority[..usize::from(row_count.min(18))];
    let mut projected_index = 0_u16;
    for source_row in 0..18 {
        if included.contains(&source_row) {
            if projected_index == row_index {
                return source_row;
            }
            projected_index += 1;
        }
    }
    17
}

fn compose_onboarding_picker_row(
    theme: &RenderTheme,
    view: &PickerView<'_>,
    row_index: u16,
    row_count: u16,
    width: u16,
) -> String {
    if width == 0 {
        return String::new();
    }
    let source_row = onboarding_projected_row_index(view, row_index, row_count);
    if let Some(choice_index) = match source_row {
        8 => Some(0),
        9 => Some(1),
        10 => Some(2),
        11 => Some(3),
        _ => None,
    } {
        let Some(choice) = view.choice_at(choice_index) else {
            return String::new();
        };
        let selected = view.choice_is_selected(choice);
        let mut row = String::from(if selected {
            &theme.selected_completion_style
        } else {
            &theme.dim_style
        });
        let marker = if selected { "   › " } else { "     " };
        append_clipped(&mut row, &format!("{marker}{}", view.choice_label(choice)), width);
        row.push_str(RESET_STYLE);
        return row;
    }

    let label = match source_row {
        0 => "   Welcome to TrogonAI Agent",
        2 => "   TrogonAI Agent can access AI models with an account, subscription, or API key.",
        3 => "   Choose a sign-in option below, or add your own API key.",
        5 => "   You can change this anytime with /setup.",
        7 => "   Get started",
        12 if visible_width_ignoring_ansi(ONBOARDING_NOTE_LINK) <= usize::from(width) => ONBOARDING_NOTE_LINK,
        12 => ONBOARDING_NOTE,
        15 => "   esc to set up later · explore all commands with /help",
        1 | 4 | 6 | 10 | 13 | 14 | 16 | 17 => "",
        _ => "",
    };
    let mut row = String::from(&theme.hint_style);
    append_clipped(&mut row, label, width);
    row.push_str(RESET_STYLE);
    row
}

fn compose_sign_in_picker_row(theme: &RenderTheme, snapshot: &SignInSnapshot, row_index: u16, width: u16) -> String {
    if width == 0 {
        return String::new();
    }
    let mut row = String::from(if matches!(row_index, 2 | 3) {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    let label = match row_index {
        0 => format!("   Sign in with {}", snapshot.provider_label()),
        1 | 4 => String::new(),
        2 => format!(
            "   Open   {}",
            trogonai_harness_text::terminal_link::browser_action(
                snapshot.verification_uri(),
                &format!("Authorize with {}", snapshot.provider_label()),
                usize::from(width.saturating_sub(10)),
            )
        ),
        3 if snapshot.user_code().is_empty() => String::new(),
        3 => format!("   Code   {}", snapshot.user_code()),
        5 => match snapshot.state() {
            SignInState::Idle => "   Preparing sign-in…",
            SignInState::Polling => "   Waiting for authorization…",
            SignInState::Succeeded => "   Authorization complete",
            SignInState::Failed => "   Sign-in failed",
            SignInState::Cancelled => "   Sign-in cancelled",
        }
        .to_owned(),
        6 => "   enter reopens browser · esc cancels".to_owned(),
        _ => String::new(),
    };
    append_clipped(&mut row, &label, width);
    row.push_str(RESET_STYLE);
    row
}

fn compose_api_key_picker_row(theme: &RenderTheme, mask_count: usize, row_index: u16, width: u16) -> String {
    if width == 0 {
        return String::new();
    }
    let mut row = String::from(if row_index == 1 {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    match row_index {
        0 => append_clipped(&mut row, "   Paste your AI Gateway API key", width),
        1 => {
            append_clipped(&mut row, "   ┃ ", width);
            if mask_count == 0 {
                row.push_str(&theme.dim_style);
                append_clipped(&mut row, "Paste or type a key", width.saturating_sub(5));
            } else {
                row.extend(std::iter::repeat_n(
                    '•',
                    mask_count.min(usize::from(width.saturating_sub(5))),
                ));
            }
        }
        2 => append_clipped(&mut row, "   enter saves · esc cancels", width),
        3 => append_clipped(&mut row, &format!("   Saves to {STORED_KEY_BACKEND_LABEL}"), width),
        _ => {}
    }
    row.push_str(RESET_STYLE);
    row
}

fn auth_picker_description_column(view: &PickerView<'_>) -> u16 {
    let column = (0..view.choice_count())
        .filter_map(|index| view.choice_at(index))
        .map(|choice| 7 + visible_width(view.choice_label(choice)))
        .fold(31, usize::max);
    u16::try_from(column).unwrap_or(u16::MAX)
}

/// Authentication rows available after fixed footer content is reserved.
#[must_use]
pub fn auth_picker_reserved_rows(view: &PickerView<'_>, terminal_rows: u16, input_extra: u16, banner_rows: u16) -> u16 {
    let row_count = auth_picker_row_count(view);
    if view.stage == PickerStage::SignIn || (view.stage == PickerStage::Root && view.include_skip) {
        let available = terminal_rows.saturating_sub(5_u16.saturating_add(input_extra).saturating_add(banner_rows));
        row_count.min(available.max(1))
    } else {
        row_count.min(active_list_picker_reserved_rows(
            terminal_rows,
            input_extra,
            banner_rows,
        ))
    }
}

/// Precomputed slash-command and skill matches for repeated layout and rendering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreparedSlashMenu<'a> {
    registry: SlashRegistry<'a>,
    prefix: &'a str,
    command_count: usize,
    skill_matches: Vec<&'a Skill>,
}

impl<'a> PreparedSlashMenu<'a> {
    /// Number of matching slash commands in this prepared menu.
    #[must_use]
    pub fn command_count(&self) -> usize {
        self.command_count
    }

    /// Number of matching slash commands and skills in this prepared menu.
    #[must_use]
    pub fn result_count(&self) -> usize {
        self.command_count.saturating_add(self.skill_matches.len())
    }

    fn entry_at(&self, index: usize) -> Option<PreparedSlashMenuEntry<'a>> {
        if index < self.command_count {
            return Some(PreparedSlashMenuEntry::Command(index));
        }
        let skill_index = index - self.command_count;
        self.skill_matches
            .get(skill_index)
            .copied()
            .map(PreparedSlashMenuEntry::Skill)
    }
}

#[derive(Clone, Copy, Debug)]
enum PreparedSlashMenuEntry<'a> {
    Command(usize),
    Skill(&'a Skill),
}

/// Builds a reusable slash-menu match list for the current prefix.
#[must_use]
pub fn prepare_slash_menu<'a>(
    registry: SlashRegistry<'a>,
    prefix: &'a str,
    skills: &'a [Skill],
) -> PreparedSlashMenu<'a> {
    let command_count = slash_completion_count(registry, prefix);
    let skill_matches = if arg_completion_anchor(prefix).is_some()
        || prefix.is_empty()
        || !prefix.starts_with('/')
        || skills.is_empty()
    {
        Vec::new()
    } else {
        MenuView::new(skills, SourceFilter::All, &prefix[1..])
            .map(|entry| &skills[entry.actual_index])
            .collect()
    };
    PreparedSlashMenu {
        registry,
        prefix,
        command_count,
        skill_matches,
    }
}

/// Computes the combined slash-command and skill picker layout.
#[must_use]
pub fn slash_menu_layout(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    selection_index: usize,
    current_window_start: usize,
    space: PickerSpace,
) -> Option<SlashMenuLayout> {
    if arg_completion_anchor(prefix).is_some() {
        return None;
    }
    let command_count = slash_completion_count(registry, prefix);
    let result_count = mixed_slash_completion_count(registry, prefix, skills);
    slash_menu_layout_for_counts(
        command_count,
        result_count,
        selection_index,
        current_window_start,
        space,
    )
}

/// Computes slash-menu layout from precomputed match counts.
#[must_use]
pub fn prepared_slash_menu_layout(
    prepared: &PreparedSlashMenu<'_>,
    selection_index: usize,
    current_window_start: usize,
    space: PickerSpace,
) -> Option<SlashMenuLayout> {
    if arg_completion_anchor(prepared.prefix).is_some() {
        return None;
    }
    slash_menu_layout_for_counts(
        prepared.command_count(),
        prepared.result_count(),
        selection_index,
        current_window_start,
        space,
    )
}

fn slash_menu_layout_for_counts(
    command_count: usize,
    result_count: usize,
    selection_index: usize,
    current_window_start: usize,
    space: PickerSpace,
) -> Option<SlashMenuLayout> {
    if result_count == 0 {
        return None;
    }
    let row_budget = inline_picker_row_budget(space.terminal_rows, space.input_extra, space.banner_rows);
    let show_header = row_budget > 2;
    let header_rows = if show_header { 2 } else { 0 };
    let selectable_rows = row_budget - header_rows;
    let selected = selection_index % result_count;
    let window_start =
        update_edge_scroll_picker_window_start(current_window_start, result_count, selected, selectable_rows);
    Some(SlashMenuLayout {
        row_count: selectable_rows + header_rows,
        selectable_rows,
        show_header,
        selected,
        command_count,
        result_count,
        window: edge_scroll_picker_window_from_start(result_count, window_start, selectable_rows),
    })
}

/// Composes one generic picker option row.
#[must_use]
pub fn compose_picker_option_row(
    theme: &RenderTheme,
    kind: PickerKind,
    start_col: u16,
    item: &str,
    selected: bool,
    width: u16,
) -> String {
    compose_picker_option_row_annotated(theme, kind, start_col, item, "", selected, width)
}

/// Composes one generic picker option row with optional trailing metadata.
#[must_use]
pub fn compose_picker_option_row_annotated(
    theme: &RenderTheme,
    kind: PickerKind,
    start_col: u16,
    item: &str,
    annotation: &str,
    selected: bool,
    width: u16,
) -> String {
    if width == 0 || start_col == 0 || start_col > width {
        return String::new();
    }

    let mut row = String::new();
    if start_col > 1 {
        append_absolute_column(&mut row, start_col);
    }
    let selected_style: &str = match kind {
        PickerKind::ModelStage | PickerKind::ProviderStage => &theme.selected_completion_style,
        PickerKind::File | PickerKind::Slash | PickerKind::Auth | PickerKind::Skills => {
            &theme.approval_button_inactive_style
        }
    };
    let base_style: &str = if selected { selected_style } else { &theme.dim_style };
    let available = usize::from(width - (start_col - 1));
    let annotation_width = if annotation.is_empty() {
        0
    } else {
        visible_width(PICKER_ANNOTATION_SEPARATOR) + visible_width(annotation)
    };
    let show_annotation = annotation_width > 0 && available >= visible_width(item) + annotation_width;
    let label_width = if show_annotation {
        available - annotation_width
    } else {
        available
    };

    row.push_str(base_style);
    append_clipped(&mut row, item, u16::try_from(label_width).unwrap_or(u16::MAX));
    if show_annotation {
        row.push_str(RESET_STYLE);
        row.push_str(&theme.dim_style);
        row.push_str(PICKER_ANNOTATION_SEPARATOR);
        row.push_str(annotation);
    }
    row.push_str(RESET_STYLE);
    row
}

/// Composes one typed workspace-file result row.
#[must_use]
pub fn compose_file_picker_option_row(
    theme: &RenderTheme,
    start_col: u16,
    item: &SearchResult<'_>,
    selected: bool,
    width: u16,
) -> String {
    if width == 0 || start_col == 0 || start_col > width {
        return String::new();
    }
    let mut row = String::new();
    if start_col > 1 {
        append_absolute_column(&mut row, start_col);
    }
    let base_style: &str = if selected {
        &theme.approval_button_inactive_style
    } else {
        &theme.dim_style
    };
    row.push_str(base_style);
    append_file_picker_label(&mut row, item, usize::from(width - (start_col - 1)), base_style);
    row.push_str(RESET_STYLE);
    row
}

/// Composes the empty, loading, or failed row for a picker.
#[must_use]
pub fn compose_picker_status_row(
    theme: &RenderTheme,
    kind: PickerKind,
    model_stage: ModelPickerStage,
    loading: bool,
    failed: bool,
    start_col: u16,
    width: u16,
) -> String {
    compose_picker_status_row_with_provider(
        theme,
        kind,
        model_stage,
        ProviderPickerStage::Provider,
        loading,
        failed,
        start_col,
        width,
    )
}

/// Composes the empty, loading, or failed row for a picker with provider-stage labels.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compose_picker_status_row_with_provider(
    theme: &RenderTheme,
    kind: PickerKind,
    model_stage: ModelPickerStage,
    provider_stage: ProviderPickerStage,
    loading: bool,
    failed: bool,
    start_col: u16,
    width: u16,
) -> String {
    if width == 0 || start_col == 0 || start_col > width {
        return String::new();
    }
    let mut row = String::new();
    if start_col > 1 {
        append_absolute_column(&mut row, start_col);
    }
    row.push_str(&theme.dim_style);
    let label = match kind {
        PickerKind::ModelStage => match model_stage {
            ModelPickerStage::Model if loading => "loading models...",
            ModelPickerStage::Model if failed => "unable to load models",
            ModelPickerStage::Model => "no matching models",
            ModelPickerStage::Effort => "no matching effort",
            ModelPickerStage::Fast => "no matching mode",
        },
        PickerKind::ProviderStage => provider_picker_status_label(provider_stage, loading, failed),
        PickerKind::File if loading => "indexing files...",
        PickerKind::File if failed => "unable to index files",
        PickerKind::File => "no matching files",
        PickerKind::Slash => "no matching slash commands",
        PickerKind::Auth => "authentication actions unavailable",
        PickerKind::Skills => "no matching skills",
    };
    append_clipped(&mut row, label, width - (start_col - 1));
    row.push_str(RESET_STYLE);
    row
}

/// Status copy for provider-picker stages once [`PickerKind`] grows a provider variant.
#[must_use]
pub fn provider_picker_status_label(stage: ProviderPickerStage, loading: bool, failed: bool) -> &'static str {
    match stage {
        ProviderPickerStage::Provider => "no matching providers",
        ProviderPickerStage::Method => "no matching sign-in methods",
        ProviderPickerStage::Team if loading => "loading teams...",
        ProviderPickerStage::Team if failed => "unable to load teams",
        ProviderPickerStage::Team => "no matching teams",
        ProviderPickerStage::KeySource => "no matching key sources",
        ProviderPickerStage::ApiKey => "",
    }
}

fn append_file_picker_label(row: &mut String, item: &SearchResult<'_>, width: usize, base_style: &str) {
    let slash_width = usize::from(item.kind == CandidateKind::Directory);
    if visible_width(item.path).saturating_add(slash_width) <= width {
        append_styled_path_range(row, item, 0, item.path.len(), base_style);
        if item.kind == CandidateKind::Directory {
            row.push('/');
        }
        return;
    }

    let basename_start = item.path.rfind('/').map_or(0, |separator| separator.saturating_add(1));
    let Some(dirname_end) = item.path.rfind('/') else {
        append_basename_projection(row, item, basename_start, width, base_style);
        return;
    };
    if width < 8 {
        append_basename_projection(row, item, basename_start, width, base_style);
        return;
    }

    let dirname = &item.path[..dirname_end];
    let directory_budget = visible_width(dirname).min((width / 3).clamp(3, 12));
    let basename_budget = width
        .saturating_sub(directory_budget)
        .saturating_sub(1)
        .saturating_sub(slash_width);
    append_styled_ellipsized_range(
        row,
        item,
        0,
        dirname_end,
        directory_budget,
        FileEllipsisPlacement::Middle,
        base_style,
    );
    append_styled_path_range(row, item, dirname_end, basename_start, base_style);
    append_styled_ellipsized_range(
        row,
        item,
        basename_start,
        item.path.len(),
        basename_budget,
        FileEllipsisPlacement::PrefixBiased,
        base_style,
    );
    if item.kind == CandidateKind::Directory {
        row.push('/');
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileEllipsisPlacement {
    Middle,
    PrefixBiased,
}

fn append_basename_projection(
    row: &mut String,
    item: &SearchResult<'_>,
    basename_start: usize,
    width: usize,
    base_style: &str,
) {
    if item.kind == CandidateKind::Directory {
        if width == 0 {
            return;
        }
        if width > 1 {
            append_styled_ellipsized_range(
                row,
                item,
                basename_start,
                item.path.len(),
                width - 1,
                FileEllipsisPlacement::PrefixBiased,
                base_style,
            );
        }
        row.push('/');
        return;
    }
    append_styled_ellipsized_range(
        row,
        item,
        basename_start,
        item.path.len(),
        width,
        FileEllipsisPlacement::PrefixBiased,
        base_style,
    );
}

fn append_styled_ellipsized_range(
    row: &mut String,
    item: &SearchResult<'_>,
    source_start: usize,
    source_end: usize,
    width: usize,
    placement: FileEllipsisPlacement,
    base_style: &str,
) {
    if width == 0 || source_start >= source_end {
        return;
    }
    let source = &item.path[source_start..source_end];
    if visible_width(source) <= width {
        append_styled_path_range(row, item, source_start, source_end, base_style);
        return;
    }
    if width == 1 {
        row.push('…');
        return;
    }
    let content_width = width - 1;
    let (prefix_width, suffix_width) = match placement {
        FileEllipsisPlacement::Middle => (content_width.div_ceil(2), content_width / 2),
        FileEllipsisPlacement::PrefixBiased => (content_width - content_width / 4, content_width / 4),
    };
    let prefix = prefix_by_width(source, prefix_width);
    let suffix = display_safe_suffix_by_width(source, suffix_width);
    append_styled_path_range(row, item, source_start, source_start + prefix.len(), base_style);
    row.push('…');
    append_styled_path_range(row, item, source_end - suffix.len(), source_end, base_style);
}

fn display_safe_suffix_by_width(source: &str, width: usize) -> &str {
    let suffix = suffix_by_width(source, width);
    if suffix.is_empty() || suffix.len() == source.len() {
        return suffix;
    }
    let mut start = 0;
    while start < suffix.len() {
        let unit = display_unit_at(suffix, start);
        if unit.cell_width() != 0 {
            break;
        }
        start += unit.byte_len();
    }
    &suffix[start..]
}

fn append_styled_path_range(
    row: &mut String,
    item: &SearchResult<'_>,
    source_start: usize,
    source_end: usize,
    base_style: &str,
) {
    let mut cursor = source_start;
    for span in &item.matched_spans {
        if span.byte_end <= source_start {
            continue;
        }
        if span.byte_start >= source_end {
            break;
        }
        let visible_start = span.byte_start.max(source_start);
        let visible_end = span.byte_end.min(source_end);
        if cursor < visible_start {
            row.push_str(&item.path[cursor..visible_start]);
        }
        row.push_str(BOLD_STYLE);
        row.push_str(&item.path[visible_start..visible_end]);
        row.push_str(RESET_STYLE);
        row.push_str(base_style);
        cursor = visible_end;
    }
    if cursor < source_end {
        row.push_str(&item.path[cursor..source_end]);
    }
}

/// Width of the command-label column in a slash completion window.
#[must_use]
pub fn slash_completion_command_column_width(registry: SlashRegistry<'_>, prefix: &str, window: Window) -> usize {
    window
        .rows()
        .filter_map(|index| nth_slash_completion_label(registry, prefix, index))
        .map(visible_width)
        .max()
        .unwrap_or(0)
        .saturating_add(2)
}

#[derive(Clone, Copy, Debug)]
enum MixedSlashCompletionEntry<'a> {
    Command(usize),
    Skill(&'a Skill),
}

/// Number of matching slash commands and top-level skill invocations.
#[must_use]
pub fn mixed_slash_completion_count(registry: SlashRegistry<'_>, prefix: &str, skills: &[Skill]) -> usize {
    let command_count = slash_completion_count(registry, prefix);
    if arg_completion_anchor(prefix).is_some() || !prefix.starts_with('/') {
        return command_count;
    }
    command_count.saturating_add(MenuView::new(skills, SourceFilter::All, &prefix[1..]).count())
}

/// Whether the nth mixed slash completion is a skill.
#[must_use]
pub fn mixed_slash_completion_is_skill(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    index: usize,
) -> bool {
    matches!(
        mixed_slash_completion_entry(registry, prefix, skills, index),
        Some(MixedSlashCompletionEntry::Skill(_))
    )
}

/// The skill at the nth mixed slash-completion position.
#[must_use]
pub fn nth_mixed_slash_completion_skill<'a>(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &'a [Skill],
    index: usize,
) -> Option<&'a Skill> {
    match mixed_slash_completion_entry(registry, prefix, skills, index)? {
        MixedSlashCompletionEntry::Command(_) => None,
        MixedSlashCompletionEntry::Skill(skill) => Some(skill),
    }
}

/// Text inserted by the nth mixed slash completion.
#[must_use]
pub fn nth_mixed_slash_completion_text<'a>(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &'a [Skill],
    index: usize,
) -> Option<&'a str> {
    match mixed_slash_completion_entry(registry, prefix, skills, index)? {
        MixedSlashCompletionEntry::Command(command_index) => nth_slash_completion(registry, prefix, command_index),
        MixedSlashCompletionEntry::Skill(skill) => Some(skill.name().as_str()),
    }
}

/// Width of the label column in a mixed slash-completion window.
#[must_use]
pub fn mixed_slash_completion_command_column_width(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    window: Window,
) -> usize {
    window
        .rows()
        .filter_map(|index| mixed_slash_completion_label(registry, prefix, skills, index))
        .map(visible_width)
        .max()
        .unwrap_or(0)
        .saturating_add(2)
}

fn mixed_slash_completion_entry<'a>(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &'a [Skill],
    index: usize,
) -> Option<MixedSlashCompletionEntry<'a>> {
    let command_count = slash_completion_count(registry, prefix);
    if index < command_count {
        return Some(MixedSlashCompletionEntry::Command(index));
    }
    if arg_completion_anchor(prefix).is_some() || !prefix.starts_with('/') {
        return None;
    }
    MenuView::new(skills, SourceFilter::All, &prefix[1..])
        .skill_at(index - command_count)
        .map(MixedSlashCompletionEntry::Skill)
}

fn mixed_slash_completion_label<'a>(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &'a [Skill],
    index: usize,
) -> Option<&'a str> {
    match mixed_slash_completion_entry(registry, prefix, skills, index)? {
        MixedSlashCompletionEntry::Command(command_index) => {
            nth_slash_completion_label(registry, prefix, command_index)
        }
        MixedSlashCompletionEntry::Skill(skill) => Some(skill.name().as_str()),
    }
}

/// Composes the slash-menu summary row.
#[must_use]
pub fn compose_slash_menu_header_row(theme: &RenderTheme, prefix: &str, layout: SlashMenuLayout, width: u16) -> String {
    if width == 0 {
        return String::new();
    }
    let noun = if layout.command_count == layout.result_count {
        "Commands"
    } else {
        "Results"
    };
    let left = if prefix == "/" {
        format!("{noun} {} · type to filter", layout.result_count)
    } else {
        format!("{noun} {}", layout.result_count)
    };
    let range = if layout.result_count > usize::from(layout.selectable_rows) {
        format!("{}–{}", layout.window.start() + 1, layout.window.end())
    } else {
        String::new()
    };
    let content_width = usize::from(width).saturating_sub(1);
    let range_width = visible_width(&range);
    let left_width = if range_width > 0 && content_width > range_width + 2 {
        content_width - range_width - 2
    } else {
        content_width
    };
    let mut row = String::from(&theme.dim_style);
    append_single_line_ellipsized(&mut row, &left, left_width);
    if range_width > 0 && content_width > range_width + 2 {
        append_spaces_to_column(&mut row, content_width - range_width);
        row.push_str(&range);
    }
    row.push_str(RESET_STYLE);
    row
}

#[derive(Clone, Copy, Debug)]
struct SlashMenuRowContent<'a> {
    label: &'a str,
    description: &'a str,
    metadata: &'a str,
}

fn slash_menu_row_content<'a>(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &'a [Skill],
    index: usize,
    include_metadata: bool,
) -> Option<SlashMenuRowContent<'a>> {
    match mixed_slash_completion_entry(registry, prefix, skills, index)? {
        MixedSlashCompletionEntry::Command(command_index) => Some(SlashMenuRowContent {
            label: nth_slash_completion_label(registry, prefix, command_index)?,
            description: nth_slash_completion_description(registry, prefix, command_index).unwrap_or(""),
            metadata: if include_metadata {
                nth_slash_completion_category(registry, prefix, command_index).map_or("", |category| category.label())
            } else {
                ""
            },
        }),
        MixedSlashCompletionEntry::Skill(skill) => Some(SlashMenuRowContent {
            label: skill.name().as_str(),
            description: skill.description(),
            metadata: if include_metadata {
                skill.source().short_label()
            } else {
                ""
            },
        }),
    }
}

/// Computes label and metadata columns across a mixed slash-menu window.
#[must_use]
pub fn mixed_slash_menu_column_widths(
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    window: Window,
    include_metadata: bool,
) -> SlashMenuColumnWidths {
    let mut widths = SlashMenuColumnWidths::default();
    for index in window.rows() {
        let Some(content) = slash_menu_row_content(registry, prefix, skills, index, include_metadata) else {
            continue;
        };
        widths.label = widths.label.max(visible_width(content.label));
        widths.metadata = widths.metadata.max(visible_width(content.metadata));
    }
    widths
}

fn prepared_slash_menu_row_content<'a>(
    prepared: &'a PreparedSlashMenu<'a>,
    index: usize,
    include_metadata: bool,
) -> Option<SlashMenuRowContent<'a>> {
    match prepared.entry_at(index)? {
        PreparedSlashMenuEntry::Command(command_index) => Some(SlashMenuRowContent {
            label: nth_slash_completion_label(prepared.registry, prepared.prefix, command_index)?,
            description: nth_slash_completion_description(prepared.registry, prepared.prefix, command_index)
                .unwrap_or(""),
            metadata: if include_metadata {
                nth_slash_completion_category(prepared.registry, prepared.prefix, command_index)
                    .map_or("", |category| category.label())
            } else {
                ""
            },
        }),
        PreparedSlashMenuEntry::Skill(skill) => Some(SlashMenuRowContent {
            label: skill.name().as_str(),
            description: skill.description(),
            metadata: if include_metadata {
                skill.source().short_label()
            } else {
                ""
            },
        }),
    }
}

/// Computes label and metadata columns across a prepared slash-menu window.
#[must_use]
pub fn prepared_slash_menu_column_widths(
    prepared: &PreparedSlashMenu<'_>,
    window: Window,
    include_metadata: bool,
) -> SlashMenuColumnWidths {
    let mut widths = SlashMenuColumnWidths::default();
    for index in window.rows() {
        let Some(content) = prepared_slash_menu_row_content(prepared, index, include_metadata) else {
            continue;
        };
        widths.label = widths.label.max(visible_width(content.label));
        widths.metadata = widths.metadata.max(visible_width(content.metadata));
    }
    widths
}

/// Composes one row of the combined slash-command and skill menu.
#[must_use]
pub fn compose_slash_menu_option_row(
    theme: &RenderTheme,
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    index: usize,
    layout: SlashMenuRowLayout,
) -> String {
    let Some(content) = slash_menu_row_content(registry, prefix, skills, index, layout.include_metadata) else {
        return String::new();
    };
    compose_slash_menu_row(theme, content, layout)
}

/// Composes one row from a prepared slash-menu match list.
#[must_use]
pub fn compose_prepared_slash_menu_option_row(
    theme: &RenderTheme,
    prepared: &PreparedSlashMenu<'_>,
    index: usize,
    layout: SlashMenuRowLayout,
) -> String {
    let Some(content) = prepared_slash_menu_row_content(prepared, index, layout.include_metadata) else {
        return String::new();
    };
    compose_slash_menu_row(theme, content, layout)
}

fn compose_slash_menu_row(theme: &RenderTheme, content: SlashMenuRowContent<'_>, layout: SlashMenuRowLayout) -> String {
    if layout.width == 0 {
        return String::new();
    }
    let mut row = String::from(if layout.selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    row.push_str("  ");
    let content_width = usize::from(layout.width).saturating_sub(1);
    let marker_width = 2;
    if content_width <= marker_width {
        row.push_str(RESET_STYLE);
        return row;
    }
    append_single_line_ellipsized(&mut row, content.label, content_width - marker_width);

    let label_width = visible_width(content.label);
    let column_gap = 3;
    let description_start = content_width.min(marker_width + layout.column_widths.label.max(label_width) + column_gap);
    append_spaces_to_column(&mut row, description_start);

    let metadata_width = visible_width(content.metadata);
    let metadata_start = content_width.saturating_sub(layout.column_widths.metadata);
    let metadata_fits =
        metadata_width > 0 && layout.column_widths.metadata > 0 && layout.column_widths.metadata <= content_width;
    let show_metadata = if content.description.is_empty() {
        metadata_fits && metadata_start >= description_start + column_gap
    } else {
        metadata_fits && metadata_start >= description_start + 24 + column_gap
    };
    let description_width = if show_metadata {
        metadata_start - description_start - column_gap
    } else {
        content_width.saturating_sub(description_start)
    };
    if !content.description.is_empty() && description_width > 0 {
        row.push_str(&theme.dim_style);
        append_single_line_ellipsized(&mut row, content.description, description_width);
    }
    if show_metadata {
        append_spaces_to_column(&mut row, metadata_start);
        row.push_str(&theme.dim_style);
        row.push_str(content.metadata);
    }
    row.push_str(RESET_STYLE);
    row
}

/// Composes one legacy slash-command completion row.
#[must_use]
pub fn compose_slash_completion_option_row(
    theme: &RenderTheme,
    registry: SlashRegistry<'_>,
    prefix: &str,
    index: usize,
    selected: bool,
    layout: CompletionRowLayout,
) -> String {
    if layout.width == 0 {
        return String::new();
    }
    let Some(label) = nth_slash_completion_label(registry, prefix, index) else {
        return String::new();
    };
    let description = nth_slash_completion_description(registry, prefix, index).unwrap_or("");
    compose_labeled_completion_option_row(theme, label, description, selected, layout)
}

/// Composes one legacy mixed command-or-skill completion row.
#[must_use]
pub fn compose_mixed_slash_completion_option_row(
    theme: &RenderTheme,
    registry: SlashRegistry<'_>,
    prefix: &str,
    skills: &[Skill],
    index: usize,
    selected: bool,
    layout: CompletionRowLayout,
) -> String {
    match mixed_slash_completion_entry(registry, prefix, skills, index) {
        Some(MixedSlashCompletionEntry::Command(command_index)) => {
            compose_slash_completion_option_row(theme, registry, prefix, command_index, selected, layout)
        }
        Some(MixedSlashCompletionEntry::Skill(skill)) => {
            compose_skill_completion_option_row(theme, skill, selected, layout)
        }
        None => String::new(),
    }
}

fn compose_skill_completion_option_row(
    theme: &RenderTheme,
    skill: &Skill,
    selected: bool,
    layout: CompletionRowLayout,
) -> String {
    compose_labeled_completion_option_row(
        theme,
        skill.name().as_str(),
        skill.source().short_label(),
        selected,
        layout,
    )
}

fn compose_labeled_completion_option_row(
    theme: &RenderTheme,
    label: &str,
    description: &str,
    selected: bool,
    layout: CompletionRowLayout,
) -> String {
    if layout.width == 0 {
        return String::new();
    }
    let label_col = if layout.start_col > 1 { layout.start_col } else { 3 };
    let mut row = String::new();
    if label_col > 1 {
        append_absolute_column(&mut row, label_col);
    }
    let before_label_width = usize::from(label_col - 1);
    let width = usize::from(layout.width);
    if before_label_width >= width {
        return row;
    }
    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_clipped(
        &mut row,
        label,
        u16::try_from(width - before_label_width).unwrap_or(u16::MAX),
    );
    row.push_str(RESET_STYLE);
    let mut visible = visible_width(label);
    while visible < layout.command_width && before_label_width + visible < width {
        row.push(' ');
        visible += 1;
    }
    if !description.is_empty() && before_label_width + visible < width {
        row.push_str(&theme.dim_style);
        append_clipped(
            &mut row,
            description,
            u16::try_from(width - before_label_width - visible).unwrap_or(u16::MAX),
        );
        row.push_str(RESET_STYLE);
    }
    row
}

#[cfg(test)]
mod tests;
