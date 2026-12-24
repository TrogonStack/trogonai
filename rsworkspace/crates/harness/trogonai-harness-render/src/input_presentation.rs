//! Presentation helpers for the footer composer.

use trogonai_harness_auth::{Choice, PickerStage, PickerView};
use trogonai_harness_commands::{SlashRegistry, arg_completion_anchor, slash_completion_prefix};
use trogonai_harness_images::write_image_badge_clipped;
use trogonai_harness_skills::Skill;
use trogonai_harness_text::terminal::TerminalSafe;
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};
use trogonai_harness_types::CredentialSource;

use crate::facade::{HintLine, RESET_STYLE, RenderTheme, build_hint_line};
use crate::footer_render_input::{
    CompactCommandMenuProjection, InputAppearance, RenderContext, UsageMenuProjection, steering_message_layout,
};
use crate::footer_usage;
use crate::picker_presentation::mixed_slash_completion_count;
pub use crate::row_text::{append_absolute_column, append_clipped, compose_divider_row};
use crate::visual_layout::{self, Event, Source, Summary, Unit, UnitKind, VisibleWindow};

mod constants;
use constants::{FREEFORM_QUESTION_HINTS, MAX_STATUS_LINE_LEN, PREDEFINED_QUESTION_HINTS};

/// Chrome painted before each composer row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ComposerPrefixStyle {
    /// The primary `❯` prompt and two-cell continuation indent.
    #[default]
    Arrow,
    /// A vertical rail used by queued prompt cards.
    Rail,
}

/// Row accounting after a multiline input is capped to the terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CappedInputRows {
    /// Maximum rows the terminal can currently display.
    pub row_limit: usize,
    /// Rows that will actually be displayed.
    pub total_lines: u16,
    /// Additional rows beyond the composer's base row.
    pub input_extra: u16,
}

/// Owned rows produced for a visible composer window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ComposedInputRows {
    /// Styled terminal rows in display order.
    pub rows: Vec<String>,
}

/// Renders steering-message rows for the footer banner.
#[must_use]
pub fn compose_steering_message_rows(
    theme: &RenderTheme,
    message: &str,
    width: u16,
    row_limit: u16,
    waits_for_boundary: bool,
) -> ComposedInputRows {
    let layout = steering_message_layout(message, width, waits_for_boundary, row_limit);
    let style: &str = if waits_for_boundary {
        &theme.dim_style
    } else {
        &theme.hint_style
    };
    let mut composed = ComposedInputRows::default();
    for (index, content) in layout.rows[..usize::from(layout.row_count)].iter().enumerate() {
        let normalized: String = content
            .chars()
            .map(|byte| if byte == '\t' { ' ' } else { byte })
            .collect();
        let safe = TerminalSafe::encode(normalized.as_bytes(), usize::MAX);
        let ellipsis = layout.truncated && index + 1 == usize::from(layout.row_count) && layout.content_width > 0;
        let content_width = layout.content_width.saturating_sub(u16::from(ellipsis));

        let mut row = String::new();
        row.push_str(style.as_ref());
        if waits_for_boundary {
            append_clipped(&mut row, "┋ ", width);
        }
        append_clipped(&mut row, safe.as_str(), content_width);
        if ellipsis {
            row.push('…');
        }
        row.push_str(RESET_STYLE);
        composed.rows.push(row);
    }
    composed
}

/// Measured composer geometry before footer row allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawInputGeometry {
    /// Complete visual-layout measurement.
    pub summary: Summary,
    /// Cursor-centered visible input rows.
    pub window: VisibleWindow,
    /// Number of visible input rows after capping.
    pub total_lines: u16,
    /// Visible rows beyond the base composer row.
    pub input_extra: u16,
    /// Number of matching slash and skill completions.
    pub slash_completion_count: usize,
    /// Whether slash completion owns the inline picker, including no-match queries.
    pub show_slash_query: bool,
    /// One-based terminal column where inline picker rows begin.
    pub picker_start_col: u16,
}

/// State that decides whether slash completion owns the inline picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlashPickerProjection {
    /// The slash picker was dismissed for the current edit state.
    pub dismissed: bool,
    /// The current edit-state trigger is slash completion.
    pub trigger_active: bool,
    /// The current input is reserved for the streaming model selector.
    pub model_shaped_input: bool,
}

impl Default for SlashPickerProjection {
    fn default() -> Self {
        Self {
            dismissed: false,
            trigger_active: true,
            model_shaped_input: false,
        }
    }
}

/// Modal and inline-picker ownership for the current footer frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InlinePickerState {
    /// Slash-picker edit-state projection.
    pub slash: SlashPickerProjection,
    /// Whether a modal surface owns the footer.
    pub modal_active: bool,
    /// Whether model query completion owns the inline picker.
    pub show_model_query: bool,
    /// Whether file query completion owns the inline picker.
    pub show_file_query: bool,
    /// Whether provider-picker completion owns the inline picker.
    pub show_provider_query: bool,
}

impl InlinePickerState {
    fn file_or_provider_query_active(self) -> bool {
        self.show_file_query || self.show_provider_query
    }
}

/// Details needed to compose question-specific footer controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QuestionInteraction {
    /// Number of choices, including the freeform slot.
    pub option_count: usize,
    /// Whether the freeform slot is selected.
    pub freeform_selected: bool,
    /// Zero-based question index.
    pub current_index: usize,
    /// Number of questions in the batch.
    pub entry_count: usize,
}

/// Maximum input rows available at this transcript boundary.
#[must_use]
pub fn input_row_limit(content_bottom: u16) -> usize {
    let max_extra = if content_bottom > 4 {
        usize::from(content_bottom / 2)
    } else {
        0
    };
    max_extra + 1
}

/// Caps a measured multiline input to the available terminal rows.
#[must_use]
pub fn capped_input_rows(total_rows: usize, content_bottom: u16, input_visible: bool) -> CappedInputRows {
    let row_limit = input_row_limit(content_bottom);
    let visible_rows = total_rows.min(row_limit);
    let total_lines = u16::try_from(visible_rows).unwrap_or(u16::MAX);
    let input_extra = if input_visible {
        total_lines.saturating_sub(1)
    } else {
        0
    };
    CappedInputRows {
        row_limit,
        total_lines,
        input_extra,
    }
}

/// Composes the collapsed queued-message summary.
#[must_use]
pub fn compose_queued_summary_row(theme: &RenderTheme, queued_count: usize, queued_paused: bool, width: u16) -> String {
    let affordance = if queued_paused { "" } else { " · ↑ to edit" };
    let label = match queued_count {
        0 => "queued".to_owned(),
        1 => format!("1 queued message{affordance}"),
        count => format!("{count} queued messages{affordance}"),
    };
    styled_clipped(&theme.hint_style, &label, width)
}

/// Composes the controls shown while reviewing a queued prompt.
#[must_use]
pub fn compose_queue_review_hint_row(
    theme: &RenderTheme,
    width: u16,
    empty_draft: bool,
    cancel_all_available: bool,
) -> String {
    let hint = if cancel_all_available {
        "paused · enter to send · press esc to cancel all queued"
    } else if empty_draft {
        "paused · delete again to remove queued prompt · enter to send unchanged"
    } else {
        "paused · enter to send"
    };
    styled_clipped(&theme.dim_style, hint, width)
}

/// Returns the command-shaped suffix currently eligible for slash completion.
#[must_use]
pub fn slash_input_prefix<'a>(registry: SlashRegistry<'_>, input: &'a str) -> &'a str {
    slash_completion_prefix(registry, input).unwrap_or("")
}

/// Returns the command-shaped suffix eligible for inline slash completion.
#[must_use]
pub fn slash_completion_picker_prefix<'a>(
    ctx: &RenderContext<'_>,
    registry: SlashRegistry<'_>,
    input: &'a str,
    picker: InlinePickerState,
) -> Option<&'a str> {
    if picker.slash.dismissed
        || picker.modal_active
        || picker.show_model_query
        || picker.file_or_provider_query_active()
    {
        return None;
    }
    if !picker.slash.trigger_active || (ctx.stream.active && picker.slash.model_shaped_input) {
        return None;
    }
    let prefix = slash_input_prefix(registry, input);
    if prefix.is_empty() { None } else { Some(prefix) }
}

fn slash_completion_picker_active(
    ctx: &RenderContext<'_>,
    registry: SlashRegistry<'_>,
    input: &str,
    picker: InlinePickerState,
) -> bool {
    slash_completion_picker_prefix(ctx, registry, input, picker).is_some()
}

/// Counts mixed command and skill completions when slash completion is active.
#[must_use]
pub fn slash_completion_picker_count(
    ctx: &RenderContext<'_>,
    registry: SlashRegistry<'_>,
    input: &str,
    skills: &[Skill],
    picker: InlinePickerState,
) -> usize {
    let Some(prefix) = slash_completion_picker_prefix(ctx, registry, input, picker) else {
        return 0;
    };
    mixed_slash_completion_count(registry, prefix, skills)
}

fn slash_raw_anchor(input: &str, prefix: &str) -> Option<usize> {
    let slash_anchor = arg_completion_anchor(prefix)?;
    if slash_anchor == 0 || prefix.len() > input.len() || slash_anchor > prefix.len() {
        return None;
    }
    Some(input.len() - prefix.len() + slash_anchor)
}

/// Measures raw input, its visible window, and inline-picker placement.
#[must_use]
pub fn measure_raw_input_geometry(
    ctx: &RenderContext<'_>,
    source: Source<'_>,
    registry: SlashRegistry<'_>,
    skills: &[Skill],
    content_bottom: u16,
    input_visible: bool,
    picker: InlinePickerState,
) -> RawInputGeometry {
    measure_raw_input_geometry_prepared(
        ctx,
        source,
        registry,
        skills,
        content_bottom,
        input_visible,
        picker,
        None,
    )
}

/// Measures raw input geometry with a precomputed slash-completion count.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn measure_raw_input_geometry_prepared(
    ctx: &RenderContext<'_>,
    source: Source<'_>,
    registry: SlashRegistry<'_>,
    skills: &[Skill],
    content_bottom: u16,
    input_visible: bool,
    mut picker: InlinePickerState,
    prepared_slash_completion_count: Option<usize>,
) -> RawInputGeometry {
    picker.show_provider_query = false;
    measure_raw_input_geometry_prepared_with_provider(
        ctx,
        source,
        registry,
        skills,
        content_bottom,
        input_visible,
        picker,
        prepared_slash_completion_count,
    )
}

/// Measures raw input geometry with provider-query and prepared slash counts.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn measure_raw_input_geometry_prepared_with_provider(
    ctx: &RenderContext<'_>,
    source: Source<'_>,
    registry: SlashRegistry<'_>,
    skills: &[Skill],
    content_bottom: u16,
    input_visible: bool,
    picker: InlinePickerState,
    prepared_slash_completion_count: Option<usize>,
) -> RawInputGeometry {
    let input = std::str::from_utf8(source.input).unwrap_or("");
    let slash_prefix = slash_input_prefix(registry, input);
    let display_source = if ctx.queued_editor_active() {
        Source::new(&[], 0, source.terminal_cols)
    } else {
        source
    };
    let raw_anchor = if ctx.queued_editor_active() {
        None
    } else if picker.show_model_query {
        Some(ctx.model_completion_anchor)
    } else if picker.show_provider_query {
        Some(ctx.provider_picker_completion_anchor)
    } else if picker.show_file_query {
        Some(ctx.file_completion_anchor)
    } else {
        slash_raw_anchor(input, slash_prefix)
    };
    let summary = visual_layout::summarize(display_source, raw_anchor);
    let capped = capped_input_rows(summary.total_rows, content_bottom, input_visible);
    let window = visual_layout::visible_window(summary.cursor.row_index, summary.total_rows, capped.row_limit);
    let slash_query_active = slash_completion_picker_active(ctx, registry, input, picker);
    let slash_completion_count = if slash_query_active {
        prepared_slash_completion_count
            .unwrap_or_else(|| slash_completion_picker_count(ctx, registry, input, skills, picker))
    } else {
        0
    };
    let show_slash_query = slash_query_active && slash_completion_count > 0;
    let picker_start_col =
        if picker.show_model_query || picker.show_provider_query || picker.show_file_query || show_slash_query {
            visual_layout::projected_anchor_column(summary, source.terminal_cols)
        } else {
            1
        };
    RawInputGeometry {
        summary,
        window,
        total_lines: capped.total_lines,
        input_extra: capped.input_extra,
        slash_completion_count,
        show_slash_query,
        picker_start_col,
    }
}

fn question_interaction_hint(question: QuestionInteraction, width: u16) -> String {
    let variants = if question.freeform_selected {
        FREEFORM_QUESTION_HINTS.as_slice()
    } else {
        PREDEFINED_QUESTION_HINTS.as_slice()
    };
    let full = if question.freeform_selected {
        "type answer    ↑↓←→ cursor    shift+↑↓ options    tab questions    enter answer    esc cancel".to_owned()
    } else {
        format!(
            "1–{} choose now    ↑↓ options    tab questions    enter answer    esc cancel",
            question.option_count
        )
    };
    let mut base = if visible_width(&full) <= usize::from(width) {
        full
    } else {
        variants
            .iter()
            .copied()
            .find(|candidate| visible_width(candidate) <= usize::from(width))
            .unwrap_or(variants[variants.len() - 1])
            .to_owned()
    };
    if question.entry_count > 1 {
        let counter = format!(
            "Question {} of {}",
            question.current_index.saturating_add(1),
            question.entry_count
        );
        let base_width = visible_width(&base);
        let counter_width = visible_width(&counter);
        if base_width.saturating_add(counter_width).saturating_add(2) <= usize::from(width) {
            base.extend(std::iter::repeat_n(
                ' ',
                usize::from(width) - base_width - counter_width,
            ));
            base.push_str(&counter);
        }
    }
    base
}

/// Returns the danger label that can be painted without covering interaction hints.
#[must_use]
pub fn danger_status_text<'a>(approval_active: bool, ctx: &'a RenderContext<'_>, width: u16) -> &'a str {
    if approval_active || ctx.question.is_some() || ctx.esc_clear_armed || ctx.esc_interrupt_armed || ctx.ctrl_c_pending
    {
        return "";
    }
    if !ctx.danger_status.is_empty() && visible_width(ctx.danger_status) <= usize::from(width) {
        return ctx.danger_status;
    }
    if !ctx.danger_status_compact.is_empty() && visible_width(ctx.danger_status_compact) <= usize::from(width) {
        return ctx.danger_status_compact;
    }
    ""
}

fn auth_picker_interaction_hint(view: &PickerView<'_>, width: u16) -> Option<String> {
    if !view.active || view.include_skip {
        return None;
    }

    if matches!(view.stage, PickerStage::ApiKey) {
        return None;
    }

    if matches!(view.stage, PickerStage::SignIn) {
        let variants = match sign_in_subscription_source(view) {
            Some(CredentialSource::ChatgptSubscription) => [
                "enter reopens browser · esc cancels",
                "enter reopens  esc cancels",
                "enter  esc",
                "enter esc",
            ],
            Some(CredentialSource::GrokSubscription) => [
                "enter reopens browser · tab enters code · esc cancels",
                "enter reopens  tab code  esc cancels",
                "enter  tab  esc",
                "enter tab esc",
            ],
            _ => return None,
        };
        return Some(widest_fitting_variant(&variants, width));
    }

    let variants = match view.stage {
        PickerStage::Root => [
            "↑↓ navigate     enter open     esc close",
            "↑↓ move  enter open  esc",
            "enter open  esc close",
            "enter esc",
        ],
        PickerStage::Connections => [
            "↑↓ navigate     enter open     esc back",
            "↑↓ move  enter open  esc",
            "enter open  esc back",
            "enter esc",
        ],
        PickerStage::ChangeTeam => [
            "type to search     ↑↓ navigate     enter use     esc back",
            "type  ↑↓ move  enter  esc",
            "↑↓ move  enter  esc",
            "enter esc",
        ],
        PickerStage::Provider | PickerStage::SwitchCredential => [
            "↑↓ navigate     enter use     esc back",
            "↑↓ move  enter use  esc",
            "enter use  esc back",
            "enter esc",
        ],
        PickerStage::SignIn | PickerStage::ApiKey => return None,
    };
    Some(widest_fitting_variant(&variants, width))
}

fn sign_in_subscription_source(view: &PickerView<'_>) -> Option<CredentialSource> {
    match view.selected_choice {
        Some(Choice::Source(source)) => Some(source),
        _ => None,
    }
}

fn widest_fitting_variant(variants: &[&str], width: u16) -> String {
    variants
        .iter()
        .copied()
        .find(|candidate| visible_width(candidate) <= usize::from(width))
        .unwrap_or(variants[variants.len() - 1])
        .to_owned()
}

/// Screen shown by the MCP footer menu.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpMenuHintScreen {
    /// The catalog browsing screen.
    #[default]
    Browse,
    /// The selected item's detail screen.
    Details,
    /// The selected item's preview screen.
    Preview,
    /// The server-addition screen.
    Add,
    /// The prompt-argument entry screen.
    Arguments,
    /// The informational screen.
    Info,
    /// The confirmation screen.
    Confirm,
}

/// Catalog section shown by the MCP footer menu.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpMenuHintSection {
    /// The server catalog.
    #[default]
    Servers,
    /// The tool catalog.
    Tools,
    /// The resource catalog.
    Resources,
    /// The prompt catalog.
    Prompts,
}

/// Detail-screen actions that may appear in the MCP menu hint row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct McpMenuDetailActionLabels {
    /// Whether the selected server can be signed in.
    pub authenticate: bool,
    /// Whether trust can be approved for the selected server.
    pub trust_approve: bool,
    /// Whether trust can be rejected for the selected server.
    pub trust_reject: bool,
    /// Whether the selected server can be removed.
    pub remove: bool,
    /// Whether the selected server can be logged out.
    pub logout: bool,
}

/// Inputs needed to compose the MCP menu hint row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct McpMenuHintProjection {
    /// Active MCP menu screen.
    pub screen: McpMenuHintScreen,
    /// Active MCP catalog section.
    pub section: McpMenuHintSection,
    /// Detail actions available for the selected server.
    pub detail_actions: McpMenuDetailActionLabels,
}

/// Composes the footer hint for the MCP menu.
#[must_use]
pub fn compose_mcp_menu_hint_row(
    theme: &RenderTheme,
    width: u16,
    ctrl_c_pending: bool,
    projection: McpMenuHintProjection,
) -> String {
    if ctrl_c_pending {
        return styled_clipped(&theme.statusline_style, "press ctrl+c again to exit", width);
    }

    let root_variants = [
        "↑↓ move  tab section  enter inspect  a add  r reload  c help  esc close",
        "↑↓ move  tab section  enter  a add  r reload  c help  esc",
        "tab enter a r c esc",
    ];
    let catalog_variants = [
        "↑↓ navigate     tab section     enter open     / filter     esc back",
        "↑↓ move  tab section  enter  / filter  esc",
        "tab enter / esc",
    ];
    let preview_variants = [
        "↑↓ scroll     i insert     esc back",
        "↑↓ scroll  i insert  esc",
        "↑↓ i esc",
    ];
    let add_variants = [
        "type field     enter next/save     tab transport     esc cancel",
        "type  enter next/save  tab transport  esc",
        "enter tab esc",
    ];
    let argument_variants = [
        "type value  enter next/preview  tab complete  esc cancel",
        "type  enter next  tab complete  esc",
        "enter tab esc",
    ];
    let confirm_variants = ["enter confirm     esc cancel", "enter confirm  esc", "enter esc"];
    let info_variants = ["esc back", "esc", "esc"];

    let variants: &[&str] = match projection.screen {
        McpMenuHintScreen::Browse => {
            if projection.section == McpMenuHintSection::Servers {
                &root_variants
            } else {
                &catalog_variants
            }
        }
        McpMenuHintScreen::Preview => &preview_variants,
        McpMenuHintScreen::Add => &add_variants,
        McpMenuHintScreen::Arguments => &argument_variants,
        McpMenuHintScreen::Info => &info_variants,
        McpMenuHintScreen::Confirm => &confirm_variants,
        McpMenuHintScreen::Details => {
            return styled_clipped(
                &theme.dim_style,
                &mcp_menu_details_hint(projection.detail_actions, width),
                width,
            );
        }
    };
    compose_widest_hint(theme, width, variants)
}

fn mcp_menu_details_hint(actions: McpMenuDetailActionLabels, width: u16) -> String {
    let mut details = String::new();
    if actions.authenticate {
        details.push_str("enter sign in  ");
    }
    if actions.trust_approve {
        details.push_str("a approve  ");
    }
    if actions.trust_reject {
        details.push_str("x reject  ");
    }
    if actions.remove {
        details.push_str("d remove  ");
    }
    if actions.logout {
        details.push_str("l logout  ");
    }
    details.push_str("c help  esc back");
    let variants = [details.as_str(), "c help  esc back", "c esc"];
    widest_fitting_variant(&variants, width)
}

/// Composes the render-context-backed status and interaction row.
#[must_use]
pub fn compose_hint_row(
    theme: &RenderTheme,
    approval_active: bool,
    active_label: Option<&str>,
    ctx: &RenderContext<'_>,
    question: Option<QuestionInteraction>,
    width: u16,
) -> String {
    let question_hint = question.map(|projection| question_interaction_hint(projection, width));
    let auth_hint = if !approval_active && question_hint.is_none() && !ctx.ctrl_c_pending {
        auth_picker_interaction_hint(&ctx.auth_picker, width)
    } else {
        None
    };
    let base_hint_line = build_hint_line(
        HintLine {
            awaiting_permission: approval_active,
            has_api_key: ctx.has_api_key || (ctx.auth_picker.active && ctx.auth_picker.include_skip),
            model: ctx.model,
            permission_mode: ctx.permission_mode,
            queued_count: ctx.queued_count,
            fast_mode: ctx.fast_mode,
            model_supports_fast: ctx.model_supports_fast,
            effort: &ctx.effort,
            model_supports_effort: ctx.model_supports_effort,
            statusline: ctx.statusline,
            width,
            output_capacity: MAX_STATUS_LINE_LEN,
        },
        theme,
    );
    let mut hint_line = if let Some(hint) = question_hint.as_deref() {
        hint.to_owned()
    } else if ctx.ctrl_c_pending {
        "press ctrl+c again to exit".to_owned()
    } else if let Some(hint) = auth_hint {
        hint
    } else if let (Some(label), Some(status)) = (ctx.selected_subagent_label, ctx.selected_subagent_status) {
        let status = match status {
            trogonai_harness_subagent::lifecycle::State::AwaitingApproval => "approval",
            trogonai_harness_subagent::lifecycle::State::Idle
            | trogonai_harness_subagent::lifecycle::State::Queued
            | trogonai_harness_subagent::lifecycle::State::Running
            | trogonai_harness_subagent::lifecycle::State::Interrupted
            | trogonai_harness_subagent::lifecycle::State::Completed
            | trogonai_harness_subagent::lifecycle::State::Failed
            | trogonai_harness_subagent::lifecycle::State::Cancelled
            | trogonai_harness_subagent::lifecycle::State::Archived => status.label(),
        };
        format!("{label} · {status} · {base_hint_line}")
    } else if ctx.subagent_view_active {
        format!("Subagent manager · tracked {} · ctrl+x exit", ctx.subagent_count)
    } else if let Some(active_label) = active_label {
        if base_hint_line.is_empty() {
            active_label.to_owned()
        } else {
            base_hint_line
        }
    } else {
        base_hint_line
    };

    let interrupt_variants = ["esc again to interrupt", "esc esc interrupt", "esc esc"];
    let mut interrupt_hint = "";
    if ctx.esc_interrupt_armed {
        let left_width = visible_width_ignoring_ansi(&hint_line);
        interrupt_hint = interrupt_variants
            .iter()
            .copied()
            .find(|candidate| usize::from(width) > left_width + visible_width(candidate))
            .unwrap_or("");
        if interrupt_hint.is_empty() {
            hint_line = "esc esc to interrupt".to_owned();
        }
    }

    let mut row = String::new();
    row.push_str(if question_hint.is_some() {
        &theme.dim_style
    } else {
        &theme.statusline_style
    });
    append_clipped(&mut row, &hint_line, width);
    row.push_str(RESET_STYLE);

    let hint_width = visible_width_ignoring_ansi(&hint_line);
    let danger = danger_status_text(approval_active, ctx, width);
    let right_text = if ctx.esc_interrupt_armed {
        interrupt_hint
    } else if ctx.esc_clear_armed {
        "esc again to clear"
    } else if question_hint.is_some() {
        ""
    } else if !danger.is_empty() {
        danger
    } else {
        ctx.upgrade_status
    };
    let right_width = visible_width(right_text);
    let danger_visible = !danger.is_empty() && right_text == danger;
    if !right_text.is_empty()
        && right_width > 0
        && ((danger_visible && usize::from(width) >= right_width)
            || (!danger_visible && usize::from(width) > hint_width + right_width))
    {
        append_absolute_column(
            &mut row,
            u16::try_from(usize::from(width) - right_width + 1).unwrap_or(u16::MAX),
        );
        row.push_str(if danger_visible {
            &theme.red_style
        } else {
            &theme.dim_style
        });
        row.push_str(right_text);
        row.push_str(RESET_STYLE);
    }
    row
}

/// Composes the footer hint for the models catalog.
#[must_use]
pub fn compose_models_menu_hint_row(theme: &RenderTheme, width: u16, ctrl_c_pending: bool) -> String {
    if ctrl_c_pending {
        return styled_clipped(&theme.statusline_style, "press ctrl+c again to exit", width);
    }
    let variants = [
        "↑↓ navigate     tab provider     enter use     esc close",
        "↑↓ navigate  tab provider  enter use  esc close",
        "↑↓ move  tab provider  enter  esc",
        "enter use  esc close",
        "enter esc",
    ];
    compose_widest_hint(theme, width, &variants)
}

/// Composes the footer hint for the appearance menu.
#[must_use]
pub fn compose_appearance_menu_hint_row(theme: &RenderTheme, width: u16) -> String {
    compose_widest_hint(
        theme,
        width,
        &[
            "↑↓ navigate     ←→ change     tab section     esc close",
            "↑↓ navigate  ←→ change  tab section  esc close",
            "↑↓ move  ←→ change  tab  esc",
            "←→ change  esc close",
            "←→ esc",
        ],
    )
}

/// Composes the footer hint for the slash-command menu.
#[must_use]
pub fn compose_slash_menu_hint_row(theme: &RenderTheme, width: u16) -> String {
    compose_widest_hint(
        theme,
        width,
        &[
            "↑↓ navigate     enter use     esc close",
            "↑↓ navigate  enter use  esc close",
            "↑↓ move  enter  esc",
            "enter use  esc close",
            "enter esc",
        ],
    )
}

/// Composes controls for the active compact slash-command menu.
#[must_use]
pub fn compose_compact_command_menu_hint_row(
    theme: &RenderTheme,
    width: u16,
    menu: &CompactCommandMenuProjection<'_>,
) -> String {
    let variants: [&str; 3] = match menu {
        CompactCommandMenuProjection::Statusline(_) => [
            "↑↓ navigate     ←→ change     esc close",
            "↑↓ move  ←→ change  esc",
            "←→ esc",
        ],
        CompactCommandMenuProjection::Sandbox(_) => [
            "↑↓ navigate     ←→ change     esc close",
            "↑↓ move  ←→ change  esc",
            "←→ esc",
        ],
        CompactCommandMenuProjection::Usage(usage) => usage_hint_variants(usage),
        CompactCommandMenuProjection::Workspace(_) => [
            "↑↓ navigate     enter use     esc close",
            "↑↓ move  enter use  esc",
            "enter esc",
        ],
        CompactCommandMenuProjection::Mcp(_) => ["↑↓ navigate     esc close", "↑↓ move  esc", "esc"],
        CompactCommandMenuProjection::Panel(_) => ["↑↓ scroll     esc close", "↑↓ scroll  esc", "esc"],
        CompactCommandMenuProjection::Session(_) => [
            "↑↓ navigate     enter resume     esc close",
            "↑↓ move  enter resume  esc",
            "enter esc",
        ],
        CompactCommandMenuProjection::Model(_) => {
            unreachable!("the models hint row is composed by compose_models_menu_hint_row")
        }
    };
    compose_widest_hint(theme, width, &variants)
}

fn usage_hint_variants(usage: &UsageMenuProjection<'_>) -> [&'static str; 3] {
    if !footer_usage::shows_tables(usage) {
        ["esc close", "esc close", "esc"]
    } else if footer_usage::codex_has_periods(usage) {
        [
            "tab period     r refresh     esc close",
            "tab period  r refresh  esc",
            "tab  r  esc",
        ]
    } else if footer_usage::is_plan(usage) {
        ["r refresh     esc close", "r refresh  esc", "r  esc"]
    } else if usage.detail {
        [
            "↑↓ next model     esc back     r refresh",
            "↑↓ model  esc back  r refresh",
            "↑↓  esc  r",
        ]
    } else {
        [
            "↑↓ model     enter detail     tab period     r refresh     esc close",
            "↑↓ model  enter detail  tab period  r refresh  esc",
            "↑↓  enter  tab  r  esc",
        ]
    }
}

fn compose_widest_hint(theme: &RenderTheme, width: u16, variants: &[&str]) -> String {
    let hint = variants
        .iter()
        .copied()
        .find(|candidate| visible_width(candidate) <= usize::from(width))
        .unwrap_or_else(|| variants.last().copied().unwrap_or(""));
    styled_clipped(&theme.dim_style, hint, width)
}

fn styled_clipped(style: impl AsRef<str>, text: &str, width: u16) -> String {
    let style_ref = style.as_ref();
    let mut row = String::with_capacity(style_ref.len() + text.len() + RESET_STYLE.len());
    row.push_str(style_ref);
    append_clipped(&mut row, text, width);
    row.push_str(RESET_STYLE);
    row
}

/// Composes the selected visual input window with composer chrome.
#[must_use]
pub fn compose_visible_input_rows(
    theme: &RenderTheme,
    source: Source<'_>,
    window: VisibleWindow,
    appearance: InputAppearance,
    prefix_style: ComposerPrefixStyle,
) -> ComposedInputRows {
    let mut result = ComposedInputRows::default();
    if window.row_count == 0 {
        return result;
    }
    let tint = input_row_tint(theme, appearance);
    let end_row = window.first_row.saturating_add(window.row_count);
    let mut current = String::new();
    let mut row_started = false;
    let mut remaining_cells = 0;
    let mut omitted_positive_unit = false;

    for event in visual_layout::iterator(source) {
        match event {
            Event::Unit(unit) => {
                if unit.row_index < window.first_row {
                    continue;
                }
                if unit.row_index >= end_row {
                    break;
                }
                start_composed_input_row(
                    &mut current,
                    source.terminal_cols,
                    unit.row_index,
                    unit.row_index == window.first_row && window.first_row > 0,
                    &mut row_started,
                    &mut remaining_cells,
                    tint,
                    prefix_style,
                    theme,
                );
                append_layout_unit(
                    &mut current,
                    source,
                    unit,
                    &mut remaining_cells,
                    &mut omitted_positive_unit,
                    tint,
                    theme,
                );
            }
            Event::RowEnd(row) => {
                if row.index < window.first_row {
                    continue;
                }
                if row.index >= end_row {
                    break;
                }
                start_composed_input_row(
                    &mut current,
                    source.terminal_cols,
                    row.index,
                    row.index == window.first_row && window.first_row > 0,
                    &mut row_started,
                    &mut remaining_cells,
                    tint,
                    prefix_style,
                    theme,
                );
                finish_composed_input_row(&mut current, source.terminal_cols, tint);
                result.rows.push(std::mem::take(&mut current));
                row_started = false;
                remaining_cells = 0;
                omitted_positive_unit = false;
                if row.index.saturating_add(1) >= end_row {
                    break;
                }
            }
        }
    }
    result
}

/// Composes a newline-terminated queued prompt using normal composer chrome.
#[must_use]
pub fn compose_queued_prompt_card(
    theme: &RenderTheme,
    source: Source<'_>,
    appearance: InputAppearance,
    prefix_style: ComposerPrefixStyle,
) -> String {
    let summary = visual_layout::summarize(source, None);
    let rows = compose_visible_input_rows(
        theme,
        source,
        VisibleWindow {
            first_row: 0,
            row_count: summary.total_rows,
        },
        appearance,
        prefix_style,
    );
    let mut out = String::new();
    for row in rows.rows {
        out.push_str(&row);
        out.push('\n');
    }
    out
}

/// Appends a dim inline completion suffix within the current row width.
pub fn append_inline_completion_suffix(
    row: &mut String,
    width: u16,
    suffix: &str,
    appearance: InputAppearance,
    theme: &RenderTheme,
) {
    if suffix.is_empty() {
        return;
    }
    let used_cells = visible_width_ignoring_ansi(row);
    if used_cells >= usize::from(width) {
        return;
    }
    let tint = input_row_tint(theme, appearance);
    row.push_str(tint);
    row.push_str(&theme.dim_style);
    append_clipped(
        row,
        suffix,
        u16::try_from(usize::from(width) - used_cells).unwrap_or(u16::MAX),
    );
    row.push_str(RESET_STYLE);
}

#[allow(clippy::too_many_arguments)]
fn start_composed_input_row(
    row: &mut String,
    width: u16,
    row_index: usize,
    hidden_above: bool,
    started: &mut bool,
    remaining_cells: &mut usize,
    tint: &str,
    prefix_style: ComposerPrefixStyle,
    theme: &RenderTheme,
) {
    if *started {
        return;
    }
    *started = true;
    row.push_str(tint);
    let prefix = visual_layout::input_prefix(row_index);
    match prefix_style {
        ComposerPrefixStyle::Arrow => {
            if hidden_above {
                row.push_str(&theme.hint_style);
                append_clipped(row, "↑ ", width);
                row.push_str(if tint.is_empty() { RESET_STYLE } else { tint });
            } else {
                append_clipped(row, prefix.bytes, width);
            }
        }
        ComposerPrefixStyle::Rail => {
            row.push_str(&theme.hint_style);
            append_clipped(row, if hidden_above { "┃↑" } else { "┃" }, width);
            row.push_str(if tint.is_empty() { RESET_STYLE } else { tint });
            if !hidden_above && width > 1 {
                append_clipped(row, " ", width - 1);
            }
        }
    }
    *remaining_cells = usize::from(width).saturating_sub(prefix.cell_width);
}

fn input_row_tint(_theme: &RenderTheme, appearance: InputAppearance) -> &str {
    match appearance {
        InputAppearance::Lines | InputAppearance::Tint => "",
    }
}

fn append_layout_unit(
    row: &mut String,
    source: Source<'_>,
    unit: Unit,
    remaining_cells: &mut usize,
    omitted_positive_unit: &mut bool,
    tint: &str,
    theme: &RenderTheme,
) {
    if *remaining_cells == 0 {
        return;
    }
    let selected = source
        .selection
        .is_some_and(|selection| unit.raw_start < selection.end() && unit.raw_end > selection.start());
    if selected {
        row.push_str("\x1b[7m");
    }
    append_layout_unit_content(row, source, unit, remaining_cells, omitted_positive_unit, tint, theme);
    if selected {
        row.push_str(RESET_STYLE);
        row.push_str(tint);
    }
}

#[allow(clippy::too_many_arguments)]
fn append_layout_unit_content(
    row: &mut String,
    source: Source<'_>,
    unit: Unit,
    remaining_cells: &mut usize,
    omitted_positive_unit: &mut bool,
    tint: &str,
    theme: &RenderTheme,
) {
    match unit.kind {
        UnitKind::Text => {
            let text = std::str::from_utf8(&source.input[unit.raw_start..unit.raw_end]).unwrap_or("\u{fffd}");
            if unit.cell_width == 0 {
                if !*omitted_positive_unit {
                    row.push_str(text);
                }
            } else if unit.cell_width <= *remaining_cells {
                row.push_str(text);
                *remaining_cells -= unit.cell_width;
                *omitted_positive_unit = false;
            } else {
                *omitted_positive_unit = true;
            }
        }
        UnitKind::PastePlaceholder => {
            let emit_cells = unit.cell_width.min(*remaining_cells);
            let text = std::str::from_utf8(&source.input[unit.raw_start..unit.raw_end]).unwrap_or("");
            append_clipped(row, text, u16::try_from(emit_cells).unwrap_or(u16::MAX));
            *remaining_cells -= emit_cells;
            *omitted_positive_unit = emit_cells < unit.cell_width;
        }
        UnitKind::Tab => {
            if unit.cell_width == 0 {
                return;
            }
            if unit.cell_width <= *remaining_cells {
                row.extend(std::iter::repeat_n(' ', unit.cell_width));
                *remaining_cells -= unit.cell_width;
                *omitted_positive_unit = false;
            } else {
                *omitted_positive_unit = true;
            }
        }
        UnitKind::SkillToken(token_index) => {
            let token = &source.skill_tokens[token_index];
            let emit_cells = unit.cell_width.min(*remaining_cells);
            if emit_cells == 0 {
                *omitted_positive_unit = unit.cell_width > 0;
                return;
            }
            row.push_str(&theme.tag_style);
            append_clipped(row, token.name(), u16::try_from(emit_cells).unwrap_or(u16::MAX));
            row.push_str(RESET_STYLE);
            row.push_str(tint);
            *remaining_cells -= emit_cells;
            *omitted_positive_unit = unit.cell_width > emit_cells;
        }
        UnitKind::ImageBadge { attachment_index } => {
            let emit_cells = unit.cell_width.min(*remaining_cells);
            if emit_cells == 0 {
                *omitted_positive_unit = unit.cell_width > 0;
                return;
            }
            let attachment = &source.images[attachment_index];
            let _ = write_image_badge_clipped(row, attachment.id, &attachment.path, emit_cells);
            row.push_str(tint);
            *remaining_cells -= emit_cells;
            *omitted_positive_unit = unit.cell_width > emit_cells;
        }
    }
}

fn finish_composed_input_row(row: &mut String, width: u16, tint: &str) {
    if visible_width_ignoring_ansi(row) < usize::from(width) {
        row.push_str("\x1b[K");
    }
    if !tint.is_empty() {
        row.push_str(RESET_STYLE);
    }
}

#[cfg(test)]
mod tests;
