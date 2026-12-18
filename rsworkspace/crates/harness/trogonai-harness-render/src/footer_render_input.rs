//! Footer input render context, menu projections, and activity helpers.

pub use crate::retired_settings::{InputAppearance, PresentationMode};
use trogonai_harness_auth::{CatalogPublicOnlyReason, PickerView};
use trogonai_harness_commands::{
    HelpMenu, SlashPresentationCategory, SlashRegistry, help_catalog_count_for_category,
    help_catalog_spec_at_for_category,
};
use trogonai_harness_config::{
    Category, Item, Menu as SettingsMenu, Snapshot, StatuslineMenu, filtered_count, item_at,
};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::{AccessLevel, Capabilities, FailureCategory};
use trogonai_harness_input::ModelPickerStage;
use trogonai_harness_input::model_query::{ModelMatch, ModelQuery};
use trogonai_harness_output::Depth as TranscriptDepth;
use trogonai_harness_output::activity::{compaction_projection, completed_turn_label, token_progress, turn_label};
use trogonai_harness_output::compaction_activity::Snapshot as CompactionSnapshot;
use trogonai_harness_output::tool_activity::{ActivityProjection, Tone};
use trogonai_harness_session::usage_menu::State as UsageMenu;
use trogonai_harness_session::{
    LoadState as SessionLoadState, ResumeFailure, SessionListScope, SessionSummary,
    filtered_count as session_filtered_count, summary_at,
};
use trogonai_harness_skills::{MenuView, Skill, SkillRuntime, SourceFilter};
use trogonai_harness_subagent::lifecycle::State as SubagentStatus;
use trogonai_harness_text::width::{
    ansi_sequence_end, display_unit_at, status_prefix_end, trim_break_whitespace, visible_width,
    visible_width_ignoring_ansi, wrap_cut_ignoring_ansi,
};
use trogonai_harness_text::{is_terminal_safe, visible_width_when_escaped};
use trogonai_harness_types::{CredentialSource, ImageAttachment, ModelId, ReasoningEffort, StreamState, UnixMillis};
use trogonai_harness_usage::dashboard::Snapshot as UsageSnapshot;
use trogonai_harness_usage::view::Period as UsagePeriod;
use trogonai_harness_workspace::file_index::SearchResult;
use trogonai_harness_workspace::{AdditionalDirectory, DirectoryMenu, WorkspaceAccess};

use trogonai_harness_input::{PastedBlock, SkillToken};
use trogonai_harness_types::{ImageToken, Span};

use crate::question_ui::QuestionPanelEntry;

use crate::activity_overlay;
use crate::facade::{RESET_STYLE, StatuslineItems};
use crate::footer_info_panel::InfoPanelRows;
use crate::render_request::ANIMATION_PADDING;
use crate::transcript_blocks::{TranscriptBlockKind, footer_boundary_gap_rows_for_tail, format_compact_command_status};
use crate::transcript_runtime::TranscriptRuntime;
use crate::viewport_runtime;

mod constants;
use constants::{CONNECTED_TOOL_STYLE, MAX_STATIC_STATUS_ACTIVITY_ROWS, MODEL_PROVIDER_FILTER_COUNT};
pub use constants::{MAX_STEERING_MESSAGE_ROWS, STEERING_COMPOSER_GAP_ROWS};

/// Whether the model picker is waiting, usable, or unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelMenuLoadState {
    /// The catalog has not settled.
    #[default]
    Loading,
    /// A snapshot is available.
    Ready,
    /// No catalog could be loaded.
    Failed,
}

/// A failure shown by the model picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelMenuFailure {
    /// What failed.
    pub category: FailureCategory,
    /// Whether trying again may work.
    pub retryable: bool,
}

/// What the picker knows about why its catalog may be incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModelMenuCatalogState {
    /// Whether the settled request was authenticated.
    pub access_level: Option<AccessLevel>,
    /// Which credential or profile declaration supplied the catalog.
    pub source: Option<CredentialSource>,
    /// Why only public models were requested.
    pub public_only_reason: Option<CatalogPublicOnlyReason>,
    /// Whether models this person can use may be absent.
    pub private_models_hidden: bool,
    /// The load or fallback failure, when there was one.
    pub failure: Option<ModelMenuFailure>,
}

/// Which provider tab the picker shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelProviderFilter {
    /// Every provider.
    #[default]
    All,
    /// Anthropic models.
    Anthropic,
    /// OpenAI models.
    OpenAi,
    /// xAI models.
    Xai,
    /// Z.ai models.
    Zai,
    /// Providers outside the four named tabs.
    Others,
}

impl ModelProviderFilter {
    pub(crate) const ALL: [Self; MODEL_PROVIDER_FILTER_COUNT] = [
        Self::All,
        Self::Anthropic,
        Self::OpenAi,
        Self::Xai,
        Self::Zai,
        Self::Others,
    ];
}

/// One row in the model picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMenuItem {
    /// Provider-qualified model identifier.
    pub id: ModelId,
    /// Capabilities resolved from this catalog entry.
    pub capabilities: Capabilities,
}

impl ModelMenuItem {
    /// Provider prefix before the first slash, or an empty string.
    #[must_use]
    pub fn provider(&self) -> &str {
        model_provider(self.id.as_str())
    }
}

/// Borrowed skills-menu state for footer rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SkillsMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// Visible skill rows.
    pub items: &'a [Skill],
    /// Active source tab.
    pub source_filter: SourceFilter,
    /// Selected display index.
    pub selected_index: usize,
    /// First visible display index.
    pub window_start: usize,
    /// Filter query.
    pub query: &'a str,
}

impl<'a> SkillsMenuProjection<'a> {
    /// Number of skills matching the active filter and query.
    #[must_use]
    pub fn item_count(self) -> usize {
        MenuView::new(self.items, self.source_filter, self.query).count()
    }

    /// Skill at one display index after filtering.
    #[must_use]
    pub fn item_at(self, display_index: usize) -> Option<&'a Skill> {
        MenuView::new(self.items, self.source_filter, self.query).skill_at(display_index)
    }
}

/// Borrowed model-menu state for footer rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// Whether rows can currently be selected.
    pub load_state: ModelMenuLoadState,
    /// Why the visible catalog may be incomplete.
    pub catalog_state: ModelMenuCatalogState,
    /// Snapshot in catalog order.
    pub items: &'a [ModelMenuItem],
    provider_index: usize,
    /// Selected row within the filtered projection.
    pub selected_index: usize,
    /// First displayed row within the filtered projection.
    pub window_start: usize,
    /// Filter query.
    pub query: &'a str,
    /// Effort or speed question asked about a picked model, when one is showing.
    pub options: Option<ModelMenuOptionsProjection<'a>>,
}

/// Effort or speed question shown after a model is picked from the catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelMenuOptionsProjection<'a> {
    /// The model the question is about.
    pub model: &'a ModelId,
    /// Which question is showing.
    pub stage: ModelPickerStage,
    /// Choices admitted by the question's query, in offer order.
    pub labels: &'a [&'a str],
    /// Highlighted row within `labels`.
    pub selected_index: usize,
    /// Current level, independent of the highlight.
    pub current: Option<&'a str>,
}

impl<'a> ModelMenuProjection<'a> {
    /// Current provider tab.
    #[must_use]
    pub fn provider_filter(self) -> ModelProviderFilter {
        ModelProviderFilter::ALL[self.provider_index.min(MODEL_PROVIDER_FILTER_COUNT - 1)]
    }

    /// Number of rows admitted by the current tab and query.
    #[must_use]
    pub fn filtered_item_count(self) -> usize {
        model_menu_filtered_item_count(self.items, self.provider_filter(), self.query)
    }

    /// Row at one display index after filtering.
    #[must_use]
    pub fn item_at(self, display_index: usize) -> Option<&'a ModelMenuItem> {
        model_menu_item_at(self.items, self.provider_filter(), self.query, display_index)
    }
}

/// Borrowed session-resume menu state for footer rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SessionMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// How far listing has progressed.
    pub load_state: SessionLoadState,
    /// Visible session summaries.
    pub summaries: &'a [SessionSummary],
    /// Whether more sessions exist beyond the page.
    pub has_more: bool,
    /// Whether another page is loading.
    pub loading_more: bool,
    /// Active listing scope.
    pub scope: SessionListScope,
    /// Selected display index.
    pub selected_index: usize,
    /// First visible display index.
    pub window_start: usize,
    /// Filter query.
    pub query: &'a str,
    /// Frame clock used for age labels.
    pub now_ms: i64,
    /// Why the last resume attempt failed, when one did.
    pub selection_failure: Option<ResumeFailure>,
    /// Whether the selected session is being opened.
    pub resuming: bool,
}

impl<'a> SessionMenuProjection<'a> {
    /// Whether a row beside the selection says how the last choice went.
    #[must_use]
    pub const fn has_selection_feedback(self) -> bool {
        self.resuming || self.selection_failure.is_some()
    }

    /// Number of sessions matching the query.
    #[must_use]
    pub fn filtered_item_count(self) -> usize {
        session_filtered_count(self.summaries, self.query)
    }

    /// Rows shown, including a trailing load-more row when applicable.
    #[must_use]
    pub fn navigation_item_count(self) -> usize {
        self.filtered_item_count() + usize::from(self.has_more)
    }

    /// Whether a display index refers to the load-more row.
    #[must_use]
    pub fn is_load_more_index(self, display_index: usize) -> bool {
        self.has_more && display_index == self.filtered_item_count()
    }

    /// Session at a display index after filtering.
    #[must_use]
    pub fn item_at(&self, display_index: usize) -> Option<&'a SessionSummary> {
        summary_at(self.summaries, self.query, display_index)
    }
}

/// Borrowed help-menu state for footer rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HelpMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// Active category filter, or `None` for all commands.
    pub category: Option<SlashPresentationCategory>,
    /// Slash-command registry backing the menu.
    pub registry: SlashRegistry<'a>,
    /// Selected display index.
    pub selected_index: usize,
    /// First visible display index.
    pub window_start: usize,
    /// Filter query.
    pub query: &'a str,
}

impl<'a> HelpMenuProjection<'a> {
    /// Number of commands matching the query.
    #[must_use]
    pub fn filtered_item_count(self) -> usize {
        help_catalog_count_for_category(self.registry, self.category, self.query)
    }

    /// Command at a display index after filtering.
    #[must_use]
    pub fn item_at(self, display_index: usize) -> Option<&'a trogonai_harness_commands::SlashSpec> {
        help_catalog_spec_at_for_category(self.registry, self.category, self.query, display_index)
    }
}

/// Borrowed settings-menu state for footer rendering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SettingsMenuProjection {
    /// Whether the menu is open.
    pub active: bool,
    /// Active settings category.
    pub category: Category,
    /// Selected display index.
    pub selected_index: usize,
    /// First visible display index.
    pub window_start: usize,
    /// Settings snapshot being edited.
    pub snapshot: Snapshot,
    /// Filter query.
    pub query: String,
    /// Nested model picker projection.
    pub models: ModelMenuProjection<'static>,
}

impl SettingsMenuProjection {
    /// Number of settings matching the query.
    #[must_use]
    pub fn filtered_item_count(&self) -> usize {
        filtered_count(&self.snapshot, self.category, &self.query)
    }

    /// Setting at a display index after filtering.
    #[must_use]
    pub fn item_at(&self, display_index: usize) -> Option<Item<'_>> {
        item_at(&self.snapshot, self.category, &self.query, display_index)
    }
}

/// Borrowed appearance-menu state for footer rendering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppearanceMenuProjection {
    /// Whether the menu is open.
    pub active: bool,
    /// Selected row.
    pub selected_index: usize,
    /// Settings snapshot being edited.
    pub snapshot: Snapshot,
}

/// Borrowed statusline-menu state for footer rendering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StatuslineMenuProjection {
    /// Whether the menu is open.
    pub active: bool,
    /// Selected row.
    pub selected_index: usize,
    /// Settings snapshot being edited.
    pub snapshot: Snapshot,
}

/// Builds a statusline-menu projection from runtime menu state.
#[must_use]
pub fn statusline_menu_projection(menu: &StatuslineMenu, snapshot: Snapshot) -> StatuslineMenuProjection {
    StatuslineMenuProjection {
        active: menu.is_open(),
        selected_index: menu.selected_index().unwrap_or(0),
        snapshot,
    }
}

/// Borrowed sandbox-menu state for footer rendering.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SandboxMenuProjection {
    /// Whether the menu is open.
    pub active: bool,
    /// Selected row.
    pub selected_index: usize,
    /// Settings snapshot being edited.
    pub snapshot: Snapshot,
    /// Whether the host OS sandbox is available.
    pub os_sandbox_available: bool,
}

/// Borrowed usage-menu state for footer rendering.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UsageMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// The period the model table lists.
    pub period: UsagePeriod,
    /// Selected model row.
    pub selected_model: usize,
    /// First visible model row.
    pub model_window_start: usize,
    /// Whether the selected model's detail screen is open.
    pub detail: bool,
    /// What the dashboard last showed.
    pub snapshot: Option<&'a UsageSnapshot>,
}

impl Default for UsageMenuProjection<'_> {
    fn default() -> Self {
        Self {
            active: false,
            period: UsagePeriod::Month,
            selected_model: 0,
            model_window_start: 0,
            detail: false,
            snapshot: None,
        }
    }
}

/// Builds a usage-menu projection from runtime menu state.
#[must_use]
pub fn usage_menu_projection(menu: &UsageMenu) -> UsageMenuProjection<'_> {
    UsageMenuProjection {
        active: menu.active,
        period: menu.period,
        selected_model: menu.selected_model,
        model_window_start: menu.model_window_start,
        detail: menu.detail,
        snapshot: menu.snapshot.as_ref(),
    }
}

/// MCP server-menu rows, composed by their owner for the frame's width.
///
/// The MCP menu presentation lives above this crate, so the footer only
/// places the rows it is handed instead of deciding what they say.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct McpMenuRows<'a> {
    /// Width-bounded rows, header first.
    pub rows: &'a [String],
}

impl McpMenuRows<'_> {
    /// Whether the menu owns the footer.
    #[must_use]
    pub const fn active(&self) -> bool {
        !self.rows.is_empty()
    }

    /// Rows the menu asks for.
    #[must_use]
    pub fn row_count(&self) -> u16 {
        u16::try_from(self.rows.len()).unwrap_or(u16::MAX)
    }
}

/// Borrowed workspace-menu state for footer rendering.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceMenuProjection<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// Selected table row.
    pub selected_row: usize,
    /// Primary workspace directory label.
    pub primary_directory: &'a str,
    /// Whether saved directories are hidden from the table.
    pub saved_suppressed: bool,
    /// Additional directory entries.
    pub entries: &'a [AdditionalDirectory],
}

/// Builds a workspace-menu projection from runtime menu state.
#[must_use]
pub fn workspace_menu_projection<'a>(
    menu: &DirectoryMenu,
    primary_directory: &'a str,
    access: &'a WorkspaceAccess,
) -> WorkspaceMenuProjection<'a> {
    WorkspaceMenuProjection {
        active: menu.is_open(),
        selected_row: menu.selected_row(access.directories()).unwrap_or(0),
        primary_directory,
        saved_suppressed: access.saved_is_suppressed(),
        entries: access.directories(),
    }
}

/// One of the compact slash-command menus that can own the footer.
#[derive(Clone, Debug, PartialEq)]
pub enum CompactCommandMenuProjection<'a> {
    /// Statusline settings.
    Statusline(StatuslineMenuProjection),
    /// Sandbox settings.
    Sandbox(SandboxMenuProjection),
    /// Usage report.
    Usage(UsageMenuProjection<'a>),
    /// Workspace directories.
    Workspace(WorkspaceMenuProjection<'a>),
    /// The Ctrl-P model catalog.
    Model(ModelMenuProjection<'a>),
    /// The MCP server menu.
    Mcp(McpMenuRows<'a>),
    /// A read-only panel such as `/status`.
    Panel(InfoPanelRows<'a>),
    /// The `/resume` session picker.
    Session(SessionMenuProjection<'a>),
}

/// Builds a settings-menu projection from runtime menu state.
#[must_use]
pub fn settings_menu_projection(menu: &SettingsMenu, snapshot: Snapshot, query: &str) -> SettingsMenuProjection {
    SettingsMenuProjection {
        active: menu.is_open(),
        category: menu.category(),
        selected_index: menu.selected_index(),
        window_start: menu.window_start(),
        snapshot,
        query: query.to_owned(),
        models: ModelMenuProjection::default(),
    }
}

/// Builds a help-menu projection from runtime menu state.
#[must_use]
pub fn help_menu_projection<'a>(
    menu: &HelpMenu,
    registry: SlashRegistry<'a>,
    query: &'a str,
) -> HelpMenuProjection<'a> {
    HelpMenuProjection {
        active: menu.is_active(),
        category: menu.category(),
        registry,
        selected_index: menu.selected_index(),
        window_start: menu.window_start(),
        query,
    }
}

/// Builds a skills-menu projection from runtime menu state.
#[must_use]
pub fn skills_menu_projection(skills: &SkillRuntime) -> SkillsMenuProjection<'_> {
    let menu = skills.menu();
    SkillsMenuProjection {
        active: skills.menu_visible(),
        items: skills.skills(),
        source_filter: menu.source_filter(),
        selected_index: menu.selected_index(),
        window_start: menu.window().start(),
        query: menu.query(),
    }
}

/// Source fields used to build a model-menu projection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelMenuSource<'a> {
    /// Whether the menu is open.
    pub active: bool,
    /// Whether rows can currently be selected.
    pub load_state: ModelMenuLoadState,
    /// Why the visible catalog may be incomplete.
    pub catalog_state: ModelMenuCatalogState,
    /// Snapshot in catalog order.
    pub items: &'a [ModelMenuItem],
    /// Selected provider tab index.
    pub provider_index: usize,
    /// Selected row within the filtered projection.
    pub selected_index: usize,
    /// First displayed row within the filtered projection.
    pub window_start: usize,
    /// Filter query.
    pub query: &'a str,
    /// Effort or speed question asked about a picked model, when one is showing.
    pub options: Option<ModelMenuOptionsProjection<'a>>,
}

/// Builds a model-menu projection from catalog runtime state.
#[must_use]
pub fn model_menu_projection(source: ModelMenuSource<'_>) -> ModelMenuProjection<'_> {
    ModelMenuProjection {
        active: source.active,
        load_state: source.load_state,
        catalog_state: source.catalog_state,
        items: source.items,
        provider_index: source.provider_index,
        selected_index: source.selected_index,
        window_start: source.window_start,
        query: source.query,
        options: source.options,
    }
}

/// Transcript presentation mode for the footer input band.
pub type MaxxingMode = crate::retired_settings::PresentationMode;

/// Entity spans and the selection overlaying a composer's text.
///
/// Pasted blocks, image tokens and skill mentions all render as one styled
/// span over a range of the text rather than as literal characters, so a
/// composer cannot be drawn from its bytes alone.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ComposerEntities<'a> {
    /// Large pastes collapsed into placeholders.
    pub pasted_blocks: &'a [PastedBlock],
    /// Attached images occupying a span of the text.
    pub image_tokens: &'a [ImageToken],
    /// Skill mentions written with a leading `$`.
    pub skill_tokens: &'a [SkillToken],
    /// Selected range, when the person has one.
    pub selection: Option<Span>,
}

/// A queued prompt being edited in place.
///
/// While this is present the live composer is blank, because the queued editor
/// has taken over the composer surface and supplies the text drawn there.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueuedEditor<'a> {
    /// Text of the prompt being edited.
    pub bytes: &'a str,
    /// Byte cursor within that text.
    pub cursor: usize,
    /// Spans overlaying the edited text.
    pub entities: ComposerEntities<'a>,
}

/// One queued prompt card shown above the composer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QueuedPromptCard {
    /// Raw card bytes.
    pub bytes: String,
    /// Measured card rows.
    pub row_count: u16,
    /// Whether the card is being edited.
    pub editing: bool,
}

/// Borrowed question state used to suppress frame-owned activity.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QuestionProjection<'a> {
    /// Entry currently being answered, or none once the batch has resolved.
    pub current_entry: Option<QuestionPanelEntry<'a>>,
    /// Index of the current question.
    pub current_index: usize,
    /// Number of questions in the batch.
    pub entry_count: usize,
}

impl RenderContext<'_> {
    /// Whether a queued prompt editor owns the composer surface.
    #[must_use]
    pub fn queued_editor_active(&self) -> bool {
        self.queued_editor.is_some()
    }
}

impl QuestionProjection<'_> {
    /// Whether the highlighted option is the one that accepts typed text.
    #[must_use]
    pub fn is_freeform_selected(&self) -> bool {
        let Some(entry) = self.current_entry else {
            return false;
        };
        if entry.options.is_empty() {
            return false;
        }
        let selected = entry.choice_index.min(entry.options.len() - 1);
        entry.options[selected].is_freeform
    }
}

/// Inputs needed to render the footer composer and its overlays.
#[derive(Clone, Debug)]
pub struct RenderContext<'a> {
    /// Suppress trogonai-owned colors while retaining emphasis and hyperlinks.
    pub no_color: bool,
    /// Slash-command registry for help rendering.
    pub slash_registry: SlashRegistry<'a>,
    /// Live turn stream state.
    pub stream: StreamState,
    /// Whether the assistant presentation tail is still draining.
    pub completed_assistant_presentation_tail: bool,
    /// Pacer emitting visible text, including the post-finish tail drain.
    pub writing_response: bool,
    /// Whether credentials are available.
    pub has_api_key: bool,
    /// Provider-qualified model name.
    pub model: &'a str,
    /// Pending image attachments.
    pub pending_images: &'a [ImageAttachment],
    /// Whether the composer is visible.
    pub composer_visible: bool,
    /// Composer chrome appearance.
    /// Transcript presentation mode.
    pub maxxing_mode: MaxxingMode,
    /// Current permission mode.
    pub permission_mode: PermissionMode,
    /// Number of queued messages.
    pub queued_count: usize,
    /// Steering messages shown above the composer while waiting for a boundary.
    pub steering_messages: &'a [&'a str],
    /// Whether steering messages should reserve rows until the next boundary.
    pub steering_waits_for_boundary: bool,
    /// Compatibility alias for callers predating the boundary terminology.
    pub steering_waits_for_tool: bool,
    /// Whether the queue is paused for review.
    pub queued_paused: bool,
    /// Whether cancel-all is available while paused.
    pub queued_cancel_all_available: bool,
    /// Expanded queued prompt cards.
    pub queued_prompt_cards: &'a [QueuedPromptCard],
    /// Total rows occupied by expanded cards.
    pub queued_prompt_card_rows: u16,
    /// The queued prompt being edited, when one is.
    pub queued_editor: Option<QueuedEditor<'a>>,
    /// Spans overlaying the live composer's text.
    pub input_entities: ComposerEntities<'a>,
    /// How the input area is set apart.
    pub input_appearance: InputAppearance,
    /// Whether the slash menu groups its commands under category headings.
    pub slash_menu_categories: bool,
    /// Number of active subagents.
    pub subagent_count: usize,
    /// Whether the subagent view is active.
    pub subagent_view_active: bool,
    /// Selected subagent id.
    pub selected_subagent_id: Option<u64>,
    /// Selected subagent label.
    pub selected_subagent_label: Option<&'a str>,
    /// Selected subagent lifecycle state.
    pub selected_subagent_status: Option<SubagentStatus>,
    /// Tool calls on the selected subagent.
    pub selected_subagent_tool_calls: usize,
    /// Activity label for the selected subagent.
    pub selected_subagent_activity: Option<&'a str>,
    /// Whether fast mode is active.
    pub fast_mode: bool,
    /// Whether the model supports fast mode.
    pub model_supports_fast: bool,
    /// Current reasoning effort.
    pub effort: ReasoningEffort,
    /// Whether the model supports reasoning effort.
    pub model_supports_effort: bool,
    /// Whether ctrl+c must be pressed again to exit.
    pub ctrl_c_pending: bool,
    /// Shimmer animation phase.
    pub shimmer_pos: i16,
    /// Frame clock in Unix milliseconds.
    pub now_ms: i64,
    /// Whether the inline model query picker is active.
    pub model_query_active: bool,
    /// Active inline model-picker stage.
    pub model_picker_stage: ModelPickerStage,
    /// Whether model completions are loading.
    pub model_completions_loading: bool,
    /// Whether model completions failed.
    pub model_completions_failed: bool,
    /// Inline model completion labels.
    pub model_completions: &'a [&'a str],
    /// Selected model completion index.
    pub model_completion_index: usize,
    /// First visible model completion index.
    pub model_completion_window_start: usize,
    /// Anchor column for model completions.
    pub model_completion_anchor: usize,
    /// Anchor column for provider-picker completions.
    pub provider_picker_completion_anchor: usize,
    /// Whether the inline file query picker is active.
    pub file_query_active: bool,
    /// Inline file completion results.
    pub file_completions: &'a [SearchResult<'a>],
    /// Selected file completion index.
    pub file_completion_index: usize,
    /// First visible file completion index.
    pub file_completion_window_start: usize,
    /// Anchor column for file completions.
    pub file_completion_anchor: usize,
    /// Whether file completions are loading.
    pub file_completions_loading: bool,
    /// Whether file completions failed.
    pub file_completions_failed: bool,
    /// Ghost suffix shown after the composer text.
    pub inline_completion_suffix: &'a str,
    /// Authentication picker view.
    pub auth_picker: PickerView<'a>,
    /// Skills catalog projection.
    pub skills_menu: SkillsMenuProjection<'a>,
    /// Model catalog projection.
    pub model_menu: ModelMenuProjection<'a>,
    /// Session-resume catalog projection.
    pub session_menu: SessionMenuProjection<'a>,
    /// Settings catalog projection.
    pub settings_menu: SettingsMenuProjection,
    /// `/help` catalog projection.
    pub help_menu: HelpMenuProjection<'a>,
    /// Appearance settings projection.
    pub appearance_menu: AppearanceMenuProjection,
    /// Statusline settings projection.
    pub statusline_menu: StatuslineMenuProjection,
    /// Sandbox settings projection.
    pub sandbox_menu: SandboxMenuProjection,
    /// Usage report projection.
    pub usage_menu: UsageMenuProjection<'a>,
    /// Workspace directory projection.
    pub workspace_menu: WorkspaceMenuProjection<'a>,
    /// MCP server-menu rows.
    pub mcp_menu: McpMenuRows<'a>,
    /// The read-only info panel, empty when none is open.
    pub info_panel: InfoPanelRows<'a>,
    /// Upgrade status text.
    pub upgrade_status: &'a str,
    /// Danger status text.
    pub danger_status: &'a str,
    /// Compact danger status text.
    pub danger_status_compact: &'a str,
    /// Whether esc-clear is armed.
    pub esc_clear_armed: bool,
    /// Whether Escape must be pressed again to interrupt active work.
    pub esc_interrupt_armed: bool,
    /// Active question prompt, when one suppresses activity.
    pub question: Option<QuestionProjection<'a>>,
    /// Status-line segments.
    pub statusline: StatuslineItems<'a>,
    /// Activity row projection from the lifecycle runtime.
    pub activity: ActivityProjection,
    /// Compaction activity shown in the footer band.
    pub compaction: CompactionSnapshot,
    /// Whether a pending prompt card should show thinking activity.
    pub pending_prompt_activity: bool,
    /// Transcript presentation depth.
    pub transcript_depth: TranscriptDepth,
}

impl Default for RenderContext<'_> {
    fn default() -> Self {
        Self {
            no_color: false,
            slash_registry: SlashRegistry::new(&[]),
            stream: StreamState::default(),
            completed_assistant_presentation_tail: false,
            writing_response: false,
            has_api_key: false,
            model: "",
            pending_images: &[],
            composer_visible: true,
            maxxing_mode: MaxxingMode::default(),
            permission_mode: PermissionMode::default(),
            queued_count: 0,
            steering_messages: &[],
            steering_waits_for_boundary: false,
            steering_waits_for_tool: false,
            queued_paused: false,
            queued_cancel_all_available: false,
            queued_prompt_cards: &[],
            queued_prompt_card_rows: 0,
            queued_editor: None,
            input_entities: ComposerEntities::default(),
            input_appearance: InputAppearance::default(),
            slash_menu_categories: false,
            subagent_count: 0,
            subagent_view_active: false,
            selected_subagent_id: None,
            selected_subagent_label: None,
            selected_subagent_status: None,
            selected_subagent_tool_calls: 0,
            selected_subagent_activity: None,
            fast_mode: false,
            model_supports_fast: false,
            effort: ReasoningEffort::default(),
            model_supports_effort: false,
            ctrl_c_pending: false,
            shimmer_pos: -ANIMATION_PADDING,
            now_ms: 0,
            model_query_active: false,
            model_picker_stage: ModelPickerStage::default(),
            model_completions_loading: false,
            model_completions_failed: false,
            model_completions: &[],
            model_completion_index: 0,
            model_completion_window_start: 0,
            model_completion_anchor: 0,
            provider_picker_completion_anchor: 0,
            file_query_active: false,
            file_completions: &[],
            file_completion_index: 0,
            file_completion_window_start: 0,
            file_completion_anchor: 0,
            file_completions_loading: false,
            file_completions_failed: false,
            inline_completion_suffix: "",
            auth_picker: PickerView::default(),
            skills_menu: SkillsMenuProjection::default(),
            model_menu: ModelMenuProjection::default(),
            session_menu: SessionMenuProjection::default(),
            settings_menu: SettingsMenuProjection::default(),
            help_menu: HelpMenuProjection::default(),
            appearance_menu: AppearanceMenuProjection::default(),
            statusline_menu: StatuslineMenuProjection::default(),
            sandbox_menu: SandboxMenuProjection {
                os_sandbox_available: true,
                ..SandboxMenuProjection::default()
            },
            usage_menu: UsageMenuProjection::default(),
            workspace_menu: WorkspaceMenuProjection::default(),
            mcp_menu: McpMenuRows::default(),
            info_panel: InfoPanelRows::default(),
            upgrade_status: "",
            danger_status: "",
            danger_status_compact: "",
            esc_clear_armed: false,
            esc_interrupt_armed: false,
            question: None,
            statusline: StatuslineItems::default(),
            activity: ActivityProjection::None,
            compaction: CompactionSnapshot::default(),
            pending_prompt_activity: false,
            transcript_depth: TranscriptDepth::Inline,
        }
    }
}

/// Returns the active compact slash-command menu, if any.
#[must_use]
pub fn active_compact_command_menu<'a>(ctx: &'a RenderContext<'a>) -> Option<CompactCommandMenuProjection<'a>> {
    if ctx.statusline_menu.active {
        return Some(CompactCommandMenuProjection::Statusline(ctx.statusline_menu.clone()));
    }
    if ctx.sandbox_menu.active {
        return Some(CompactCommandMenuProjection::Sandbox(ctx.sandbox_menu.clone()));
    }
    if ctx.usage_menu.active {
        return Some(CompactCommandMenuProjection::Usage(ctx.usage_menu));
    }
    if ctx.workspace_menu.active {
        return Some(CompactCommandMenuProjection::Workspace(ctx.workspace_menu));
    }
    if ctx.info_panel.active() {
        return Some(CompactCommandMenuProjection::Panel(ctx.info_panel));
    }
    if ctx.mcp_menu.active() {
        return Some(CompactCommandMenuProjection::Mcp(ctx.mcp_menu));
    }
    if ctx.model_menu.active {
        return Some(CompactCommandMenuProjection::Model(ctx.model_menu));
    }
    if ctx.session_menu.active {
        return Some(CompactCommandMenuProjection::Session(ctx.session_menu));
    }
    None
}

/// Expanded queued cards plus blank rows between adjacent prompts.
#[must_use]
pub fn queued_card_content_rows(ctx: &RenderContext<'_>) -> u16 {
    let between_cards = ctx
        .queued_prompt_cards
        .len()
        .saturating_sub(1)
        .min(usize::from(u16::MAX)) as u16;
    ctx.queued_prompt_card_rows.saturating_add(between_cards)
}

/// Blank rows framing expanded queued cards.
#[must_use]
pub fn queued_card_spacer_rows(ctx: &RenderContext<'_>) -> u16 {
    let above_hint = u16::from(ctx.queued_paused);
    1_u16.saturating_add(above_hint)
}

/// Borrowed slices for at most two visible steering rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SteeringMessageLayout<'a> {
    /// Visible row slices into the source message.
    pub rows: [&'a str; 2],
    /// Number of populated rows.
    pub row_count: u16,
    /// Usable content width for one row.
    pub content_width: u16,
    /// Whether additional message text was truncated.
    pub truncated: bool,
}

fn steering_unit_width(raw: &str) -> usize {
    let bytes = raw.as_bytes();
    let mut width = 0;
    let mut safe_start = 0;
    let mut index = 0;
    while index < raw.len() {
        let unit = display_unit_at(raw, index);
        let end = index + unit.byte_len();
        if !is_terminal_safe(&bytes[index..end]) {
            width += visible_width(&raw[safe_start..index]);
            width += visible_width_when_escaped(&bytes[index..end]);
            safe_start = end;
        }
        index = end;
    }
    width + visible_width(&raw[safe_start..])
}

/// Lays out at most two visible steering rows shared by measurement and painting.
#[must_use]
pub fn steering_message_layout<'a>(
    message: &'a str,
    width: u16,
    waits_for_boundary: bool,
    row_limit: u16,
) -> SteeringMessageLayout<'a> {
    let mut layout = SteeringMessageLayout {
        content_width: if waits_for_boundary {
            width.saturating_sub(2)
        } else {
            width
        },
        ..SteeringMessageLayout::default()
    };
    let limit = row_limit.min(MAX_STEERING_MESSAGE_ROWS);
    let bytes = message.as_bytes();
    let mut offset = 0;
    while layout.row_count < limit {
        let start = offset;
        let mut cells = 0_usize;
        let mut ellipsis_end = start;
        let mut last_space = None;
        while offset < message.len() && bytes[offset] != b'\n' && bytes[offset] != b'\r' {
            let unit = display_unit_at(message, offset);
            let raw = &message[offset..offset + unit.byte_len()];
            let unit_width = if bytes[offset] == b'\t' {
                1
            } else if is_terminal_safe(raw.as_bytes()) {
                unit.cell_width()
            } else {
                steering_unit_width(raw)
            };
            if unit_width > usize::from(layout.content_width) - cells {
                break;
            }
            if bytes[offset] == b' ' || bytes[offset] == b'\t' {
                last_space = Some(offset);
            }
            cells += unit_width;
            offset += unit.byte_len();
            if cells < usize::from(layout.content_width) {
                ellipsis_end = offset;
            }
        }
        let mut end = offset;
        let soft_separator = offset < bytes.len() && (bytes[offset] == b' ' || bytes[offset] == b'\t');
        if soft_separator {
            while offset < bytes.len() && (bytes[offset] == b' ' || bytes[offset] == b'\t') {
                offset += 1;
            }
        }
        let hard_break = offset < bytes.len() && (bytes[offset] == b'\n' || bytes[offset] == b'\r');
        if hard_break {
            let cr = bytes[offset] == b'\r';
            offset += 1;
            if cr && offset < bytes.len() && bytes[offset] == b'\n' {
                offset += 1;
            }
        } else if !soft_separator
            && offset < bytes.len()
            && let Some(space) = last_space
            && space > start
        {
            end = space;
            offset = space + 1;
        }
        layout.rows[usize::from(layout.row_count)] = &message[start..end];
        layout.row_count += 1;
        if offset == bytes.len() {
            break;
        }
        if layout.row_count == limit || (!hard_break && end == start) {
            layout.rows[usize::from(layout.row_count - 1)] = &message[start..ellipsis_end.min(end)];
            layout.truncated = true;
            break;
        }
    }
    layout
}

/// Rows occupied by steering messages plus the composer gap.
#[must_use]
pub fn steering_banner_rows_for_messages(messages: &[&str], waits_for_boundary: bool, width: u16) -> u16 {
    if messages.is_empty() || !waits_for_boundary {
        return 0;
    }
    let mut rows = 0_u16;
    for message in messages {
        rows = rows.saturating_add(
            steering_message_layout(message, width, waits_for_boundary, MAX_STEERING_MESSAGE_ROWS).row_count,
        );
    }
    rows.saturating_add(STEERING_COMPOSER_GAP_ROWS)
}

/// Rows occupied by the steering banner for one render context.
#[must_use]
pub fn steering_banner_rows(ctx: &RenderContext<'_>, width: u16) -> u16 {
    steering_banner_rows_for_messages(
        ctx.steering_messages,
        ctx.steering_waits_for_boundary || ctx.steering_waits_for_tool,
        width,
    )
}

/// Rows between transient activity and the transcript tail.
#[must_use]
pub fn transient_activity_gap_rows(shell: &TranscriptRuntime, tool_before_activity: bool) -> u16 {
    if tool_before_activity && shell.store.presentation_mode == PresentationMode::Minimal {
        return 0;
    }
    viewport_runtime::transient_assistant_gap_rows(shell.entries())
}

/// Activity-overlay placement inputs derived from one frame.
#[must_use]
pub fn activity_overlay_input(
    shell: &TranscriptRuntime,
    projection: &ActivityProjection,
    place_mid_line_active: bool,
    cursor_row: u16,
    cursor_col: u16,
    footer_top_for_extra: u16,
) -> activity_overlay::Input {
    let entry_bound_active = matches!(projection, ActivityProjection::ToolSlot { .. });
    let active_label_present = match projection {
        ActivityProjection::TurnThinking { .. } => true,
        ActivityProjection::ToolSlot { thinking_label, .. } => thinking_label.is_some(),
        ActivityProjection::None => false,
    };
    let tool_before_activity = matches!(
        projection,
        ActivityProjection::ToolSlot {
            thinking_label: Some(_),
            ..
        }
    );
    let stream_active = matches!(projection, ActivityProjection::ToolSlot { active: true, .. });
    let placement_cursor_col = if entry_bound_active && stream_active && cursor_col == 1 {
        2
    } else {
        cursor_col
    };
    activity_overlay::Input {
        active_label_present,
        activity_rows: activity_projection_rows(projection, shell.layout.cols()),
        tool_before_activity,
        cursor_row,
        cursor_col: placement_cursor_col,
        transient_gap_rows: transient_activity_gap_rows(shell, tool_before_activity),
        place_mid_line_active,
        entry_bound_active,
        stream_active,
        footer_top_for_extra,
        footer_clearance_rows: if active_label_present {
            footer_boundary_gap_rows_for_tail(Some(TranscriptBlockKind::TurnSummary))
        } else {
            0
        },
    }
}

/// Rows occupied by one activity projection at this terminal width.
#[must_use]
pub fn activity_projection_rows(projection: &ActivityProjection, cols: u16) -> u16 {
    match projection {
        ActivityProjection::TurnThinking { label, tone } => {
            if *tone == Tone::Thinking {
                1
            } else {
                wrapped_status_row_count(label, cols, MAX_STATIC_STATUS_ACTIVITY_ROWS)
            }
        }
        ActivityProjection::None | ActivityProjection::ToolSlot { .. } => 1,
    }
}

/// Resolves the frame-owned activity row, suppressing tool slots when needed.
#[must_use]
pub fn frame_owned_activity_projection(
    buf: &mut [u8],
    shell: &TranscriptRuntime,
    ctx: &RenderContext<'_>,
    approval_active: bool,
) -> ActivityProjection {
    let _ = shell;
    if approval_active || ctx.question.is_some() {
        return ActivityProjection::None;
    }
    let compaction = compaction_projection(&ctx.compaction, &ctx.stream, UnixMillis::new(ctx.now_ms));
    if compaction == ActivityProjection::None && !ctx.stream.active && ctx.pending_prompt_activity {
        return ActivityProjection::TurnThinking {
            label: "• Thinking".to_owned(),
            tone: Tone::Thinking,
        };
    }
    match &ctx.activity {
        ActivityProjection::ToolSlot { .. } => {}
        ActivityProjection::TurnThinking { tone, .. } => {
            if *tone != Tone::Thinking {
                return ctx.activity.clone();
            }
        }
        ActivityProjection::None => {}
    }
    if compaction != ActivityProjection::None {
        return compaction;
    }
    turn_activity_projection(buf, ctx)
}

fn turn_activity_projection(buf: &mut [u8], ctx: &RenderContext<'_>) -> ActivityProjection {
    if !ctx.stream.active {
        if !ctx.writing_response && !ctx.completed_assistant_presentation_tail {
            return ActivityProjection::None;
        }
        let label = write_label(buf, completed_turn_label(&ctx.stream));
        return ActivityProjection::TurnThinking {
            label: label.to_owned(),
            tone: Tone::Neutral,
        };
    }
    let mut visible_stream = ctx.stream.clone();
    visible_stream.last_activity_kind = None;
    if let Some(label) = turn_label(&visible_stream, UnixMillis::new(ctx.now_ms)) {
        let label = write_label(buf, label);
        return ActivityProjection::TurnThinking {
            label: label.to_owned(),
            tone: Tone::Thinking,
        };
    }
    ActivityProjection::TurnThinking {
        label: "• Thinking".to_owned(),
        tone: Tone::Thinking,
    }
}

fn tool_slot_label_with_tokens<'a>(buf: &'a mut [u8], label: &'a str, stream: &StreamState) -> &'a str {
    let mut end = label.len().min(buf.len());
    buf[..end].copy_from_slice(label.as_bytes().get(..end).unwrap_or_default());
    if let Some(progress) = token_progress(stream.token_progress) {
        let suffix = format!(" {progress}");
        let available = buf.len().saturating_sub(end);
        let copied = suffix.len().min(available);
        buf[end..end + copied].copy_from_slice(&suffix.as_bytes()[..copied]);
        end += copied;
    }
    std::str::from_utf8(&buf[..end]).unwrap_or(label)
}

fn append_connected_tool_label(out: &mut Vec<u8>, label: &str, cols: u16) {
    let mut marker_start = 0;
    while marker_start < label.len() && label.as_bytes()[marker_start] == 0x1b {
        let ansi_end = ansi_sequence_end(label, marker_start);
        if ansi_end <= marker_start {
            break;
        }
        marker_start = ansi_end;
    }
    let marker = display_unit_at(label, marker_start);
    if marker.byte_len() == 0 {
        return;
    }
    let marker_end = (marker_start + marker.byte_len()).min(label.len());
    let marker_bytes = &label.as_bytes()[marker_start..marker_end];
    let line_end = label[marker_end..].find('\n').unwrap_or(label.len() - marker_end) + marker_end;

    let mut connected = Vec::new();
    connected.extend_from_slice(CONNECTED_TOOL_STYLE.as_bytes());
    if marker_bytes == "●".as_bytes() || marker_bytes == "▪".as_bytes() || marker_bytes == "■".as_bytes() {
        connected.extend_from_slice("└".as_bytes());
        append_without_ansi(&mut connected, &label[marker_end..line_end]);
    } else {
        append_without_ansi(&mut connected, &label[..line_end]);
    }

    let clipped = format_compact_command_status(&connected, cols);
    out.extend_from_slice(&clipped);
    out.extend_from_slice(RESET_STYLE.as_bytes());
}

fn append_without_ansi(out: &mut Vec<u8>, text: &str) {
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] == 0x1b {
            let ansi_end = ansi_sequence_end(text, index);
            if ansi_end > index {
                index = ansi_end;
                continue;
            }
        }
        out.push(text.as_bytes()[index]);
        index += 1;
    }
}

/// Visible activity label for one projection, when any.
#[must_use]
pub fn activity_projection_label(projection: &ActivityProjection) -> Option<&str> {
    match projection {
        ActivityProjection::None => None,
        ActivityProjection::TurnThinking { label, .. } => Some(label),
        ActivityProjection::ToolSlot {
            thinking_label,
            fallback_label,
            ..
        } => thinking_label.as_deref().or(Some(fallback_label.as_str())),
    }
}

fn wrapped_status_row_count(label: &str, cols: u16, max_rows: u16) -> u16 {
    if max_rows <= 1 || cols == 0 {
        return 1;
    }
    if visible_width_ignoring_ansi(label) <= usize::from(cols) {
        return 1;
    }

    let safe_cols = usize::from(cols).max(1);
    let prefix_end = status_prefix_end(label);
    let prefix_width = visible_width_ignoring_ansi(&label[..prefix_end]);
    let mut remaining = &label[prefix_end..];
    let mut row_count = 0_u16;
    let mut first = true;
    while !remaining.is_empty() && row_count < max_rows {
        let indent_width = if first { prefix_width } else { prefix_width.max(1) };
        let available = if safe_cols > indent_width {
            safe_cols - indent_width
        } else {
            1
        };
        let mut chunk = wrap_cut_ignoring_ansi(remaining, available);
        if chunk.is_empty() {
            let unit = display_unit_at(remaining, 0);
            chunk = &remaining[..unit.byte_len()];
        }
        remaining = trim_break_whitespace(&remaining[chunk.len()..]);
        row_count = row_count.saturating_add(1);
        first = false;
    }
    row_count.max(1)
}

/// Fallback activity label written into a scratch buffer when needed.
#[must_use]
pub fn activity_fallback_label<'a>(
    buf: &'a mut [u8],
    projection: &'a ActivityProjection,
    stream: &StreamState,
) -> &'a str {
    match projection {
        ActivityProjection::None => "",
        ActivityProjection::TurnThinking { label, .. } => label,
        ActivityProjection::ToolSlot {
            thinking_label,
            fallback_label,
            ..
        } if thinking_label.is_some() => fallback_label,
        ActivityProjection::ToolSlot { fallback_label, .. } => tool_slot_label_with_tokens(buf, fallback_label, stream),
    }
}

/// Appends the connected tool label for a tool-slot projection.
pub fn append_activity_tool_label(out: &mut Vec<u8>, projection: &ActivityProjection, cols: u16) {
    if let ActivityProjection::ToolSlot {
        thinking_label: Some(_),
        fallback_label,
        ..
    } = projection
    {
        append_connected_tool_label(out, fallback_label, cols);
    }
}

fn write_label(buf: &mut [u8], label: String) -> &str {
    let end = label.len().min(buf.len());
    buf[..end].copy_from_slice(label.as_bytes().get(..end).unwrap_or_default());
    std::str::from_utf8(&buf[..end]).unwrap_or("")
}

fn model_provider(model_id: &str) -> &str {
    model_id.split('/').next().unwrap_or("")
}

fn model_menu_filtered_item_count(items: &[ModelMenuItem], provider_filter: ModelProviderFilter, query: &str) -> usize {
    let query = ModelQuery::new(query);
    items
        .iter()
        .filter(|item| model_menu_item_match(item, provider_filter, &query) != ModelMatch::None)
        .count()
}

fn model_menu_item_at<'a>(
    items: &'a [ModelMenuItem],
    provider_filter: ModelProviderFilter,
    query: &str,
    display_index: usize,
) -> Option<&'a ModelMenuItem> {
    let query = ModelQuery::new(query);
    let mut remaining = display_index;
    for rank in ModelMatch::RANKED {
        for item in items {
            if model_menu_item_match(item, provider_filter, &query) != rank {
                continue;
            }
            if remaining == 0 {
                return Some(item);
            }
            remaining -= 1;
        }
    }
    None
}

fn model_menu_item_match(
    item: &ModelMenuItem,
    provider_filter: ModelProviderFilter,
    query: &ModelQuery<'_>,
) -> ModelMatch {
    if !provider_matches_filter(item.provider(), provider_filter) {
        return ModelMatch::None;
    }
    query.rank(item.id.as_str())
}

fn provider_matches_filter(provider: &str, filter: ModelProviderFilter) -> bool {
    let known = if provider.eq_ignore_ascii_case("anthropic") {
        Some(ModelProviderFilter::Anthropic)
    } else if provider.eq_ignore_ascii_case("openai") {
        Some(ModelProviderFilter::OpenAi)
    } else if provider.eq_ignore_ascii_case("xai") {
        Some(ModelProviderFilter::Xai)
    } else if provider.eq_ignore_ascii_case("zai") {
        Some(ModelProviderFilter::Zai)
    } else {
        None
    };
    match filter {
        ModelProviderFilter::All => true,
        ModelProviderFilter::Anthropic
        | ModelProviderFilter::OpenAi
        | ModelProviderFilter::Xai
        | ModelProviderFilter::Zai => known == Some(filter),
        ModelProviderFilter::Others => known.is_none(),
    }
}

#[cfg(test)]
mod tests;
