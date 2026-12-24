//! Model-menu row layout and rendering for footer and catalog screens.

use trogonai_harness_auth::CatalogPublicOnlyReason;
use trogonai_harness_gateway::{AccessLevel, Capabilities, FailureCategory};
use trogonai_harness_input::ModelPickerStage;
use trogonai_harness_text::width::{visible_width, visible_width_ignoring_ansi};
use trogonai_harness_types::CredentialSource;

use crate::facade::{RESET_STYLE, RenderTheme};
use crate::footer_render_input::{
    ModelMenuCatalogState, ModelMenuFailure, ModelMenuItem, ModelMenuLoadState, ModelMenuOptionsProjection,
    ModelMenuProjection, ModelProviderFilter,
};
use crate::picker_presentation::update_edge_scroll_picker_window_start;
use crate::row_text::{
    append_clipped, append_single_line_ellipsized, append_single_line_middle_ellipsized, append_spaces_to_column,
};

mod constants;
use constants::{HEADER_ROWS, ITEM_ROWS, MODEL_PROVIDER_FILTER_COUNT, ROOMY_TOP_GAP_ROWS, STATUS_GAP_ROWS};
pub use constants::{MAX_INLINE_ROWS, MAX_VISIBLE_ITEMS};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ModelMenuLayout {
    match_count: usize,
    selected: usize,
    visible_items: u16,
    first_item_row: u16,
    item_stride: u16,
    show_header: bool,
    state_row: Option<u16>,
    status_row: Option<u16>,
    row_count: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ProviderTabs {
    indices: [usize; MODEL_PROVIDER_FILTER_COUNT],
    len: usize,
}

impl ProviderTabs {
    fn build(items: &[ModelMenuItem]) -> Self {
        let mut tabs = Self::default();
        for (index, filter) in ModelProviderFilter::ALL.into_iter().enumerate() {
            if model_provider_filter_available(items, filter) {
                tabs.indices[tabs.len] = index;
                tabs.len += 1;
            }
        }
        tabs
    }

    fn active_position(self, active_index: usize) -> usize {
        self.indices[..self.len]
            .iter()
            .position(|index| *index == active_index)
            .unwrap_or(0)
    }
}

impl ModelMenuLayout {
    fn build(projection: ModelMenuProjection<'_>, row_budget: u16) -> Self {
        if row_budget == 0 {
            return Self::default();
        }
        if let Some(options) = projection.options {
            return Self::build_options(options, row_budget);
        }

        let match_count = projection.filtered_item_count();
        let selected = if match_count > 0 {
            projection.selected_index % match_count
        } else {
            0
        };
        if projection.load_state != ModelMenuLoadState::Ready || match_count == 0 {
            let state_row = if row_budget == 1 {
                0
            } else if row_budget == 2 {
                1
            } else {
                HEADER_ROWS + ROOMY_TOP_GAP_ROWS
            };
            let mut row_count = state_row + 1;
            let show_status = projection.load_state == ModelMenuLoadState::Ready
                && loaded_catalog_status_text(projection.catalog_state).is_some()
                && row_budget > row_count + STATUS_GAP_ROWS;
            let status_row = show_status.then_some(row_count + STATUS_GAP_ROWS);
            if let Some(row) = status_row {
                row_count = row + 1;
            }
            return Self {
                match_count,
                selected,
                show_header: row_budget > 1,
                state_row: Some(state_row),
                status_row,
                row_count,
                ..Self::default()
            };
        }
        if row_budget == 1 {
            return Self {
                match_count,
                selected,
                visible_items: 1,
                first_item_row: 0,
                show_header: false,
                row_count: 1,
                item_stride: ITEM_ROWS,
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
                item_stride: ITEM_ROWS,
                ..Self::default()
            };
        }

        let first_item_row = HEADER_ROWS + ROOMY_TOP_GAP_ROWS;
        let item_budget = row_budget - first_item_row;
        let visible_items = u16::try_from(
            match_count
                .min(usize::from(item_budget.max(1)))
                .min(usize::from(MAX_VISIBLE_ITEMS)),
        )
        .unwrap_or(u16::MAX);
        let show_status = loaded_catalog_status_text(projection.catalog_state).is_some()
            && item_budget - visible_items > STATUS_GAP_ROWS;
        let status_row = show_status.then_some(first_item_row + visible_items + STATUS_GAP_ROWS);
        let status_rows = u16::from(show_status) * (STATUS_GAP_ROWS + 1);
        Self {
            match_count,
            selected,
            visible_items,
            first_item_row,
            item_stride: ITEM_ROWS,
            show_header: true,
            status_row,
            row_count: first_item_row + visible_items + status_rows,
            ..Self::default()
        }
    }
}

impl ModelMenuLayout {
    fn build_options(options: ModelMenuOptionsProjection<'_>, row_budget: u16) -> Self {
        let match_count = options.labels.len();
        let selected = if match_count > 0 {
            options.selected_index % match_count
        } else {
            0
        };
        let first_item_row = match row_budget {
            1 => 0,
            2 => HEADER_ROWS,
            _ => HEADER_ROWS + ROOMY_TOP_GAP_ROWS,
        };
        if match_count == 0 {
            return Self {
                match_count,
                show_header: first_item_row > 0,
                state_row: Some(first_item_row),
                row_count: first_item_row + 1,
                ..Self::default()
            };
        }
        let visible_items = u16::try_from(
            match_count
                .min(usize::from(row_budget - first_item_row))
                .min(usize::from(MAX_VISIBLE_ITEMS)),
        )
        .unwrap_or(u16::MAX);
        Self {
            match_count,
            selected,
            visible_items,
            first_item_row,
            item_stride: ITEM_ROWS,
            show_header: first_item_row > 0,
            row_count: first_item_row + visible_items,
            ..Self::default()
        }
    }
}

/// Total rows occupied by the model menu.
#[must_use]
pub fn menu_row_count(projection: ModelMenuProjection<'_>, max_rows: u16) -> u16 {
    ModelMenuLayout::build(projection, max_rows).row_count
}

/// Selectable model rows visible within one row budget.
#[must_use]
pub fn visible_navigation_items_for_budget(projection: ModelMenuProjection<'_>, row_budget: u16) -> u16 {
    ModelMenuLayout::build(projection, row_budget).visible_items
}

/// Renders one model-menu row.
#[must_use]
pub fn compose_model_menu_row(
    theme: &RenderTheme,
    projection: ModelMenuProjection<'_>,
    row_index: u16,
    width: u16,
    row_count: u16,
) -> String {
    if width == 0 || row_index >= row_count {
        return String::new();
    }

    let layout = ModelMenuLayout::build(projection, row_count);
    if let Some(options) = projection.options {
        return compose_options_row(theme, options, layout, row_index, width);
    }
    if layout.show_header && row_index == 0 {
        return compose_header_row(theme, projection, width);
    }
    if projection.load_state != ModelMenuLoadState::Ready || layout.match_count == 0 {
        if layout.state_row == Some(row_index) {
            return compose_state_row(theme, projection, width);
        }
        if layout.status_row == Some(row_index) {
            let Some(text) = loaded_catalog_status_text(projection.catalog_state) else {
                return String::new();
            };
            return compose_dimmed_row(theme, text, width);
        }
        return String::new();
    }
    if let Some(status_row) = layout.status_row
        && row_index == status_row
    {
        let Some(text) = loaded_catalog_status_text(projection.catalog_state) else {
            return String::new();
        };
        return compose_dimmed_row(theme, text, width);
    }
    if row_index < layout.first_item_row {
        return String::new();
    }

    let body_offset = row_index - layout.first_item_row;
    let visible_offset = body_offset / layout.item_stride;
    if visible_offset >= layout.visible_items {
        return String::new();
    }
    let item_row = body_offset % layout.item_stride;
    let window_start = update_edge_scroll_picker_window_start(
        projection.window_start,
        layout.match_count,
        layout.selected,
        layout.visible_items,
    );
    let display_index = window_start + usize::from(visible_offset);
    let Some(item) = projection.item_at(display_index) else {
        return String::new();
    };

    if item_row == 0 {
        return compose_title_row(
            theme,
            item,
            display_index == layout.selected,
            model_facts_column(projection, width),
            width,
        );
    }
    String::new()
}

fn compose_options_row(
    theme: &RenderTheme,
    options: ModelMenuOptionsProjection<'_>,
    layout: ModelMenuLayout,
    row_index: u16,
    width: u16,
) -> String {
    if layout.show_header && row_index == 0 {
        let mut row = String::from(&theme.selected_completion_style);
        row.push_str(options_title(options.stage));
        row.push_str(RESET_STYLE);
        row.push_str("  ");
        row.push_str(&theme.dim_style);
        row.push_str(options.model.as_str());
        return clone_clipped_row(&row, width);
    }
    if layout.state_row == Some(row_index) {
        return compose_dimmed_row(theme, options_empty_text(options.stage), width);
    }
    if row_index < layout.first_item_row {
        return String::new();
    }
    let visible_offset = row_index - layout.first_item_row;
    if visible_offset >= layout.visible_items {
        return String::new();
    }
    let window_start =
        update_edge_scroll_picker_window_start(0, layout.match_count, layout.selected, layout.visible_items);
    let display_index = window_start + usize::from(visible_offset);
    let Some(label) = options.labels.get(display_index) else {
        return String::new();
    };
    let mut row = String::from("  ");
    row.push_str(if display_index == layout.selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    append_single_line_ellipsized(&mut row, label, usize::from(width).saturating_sub(2));
    if options.current == Some(*label) {
        row.push_str(" (current)");
    }
    row.push_str(RESET_STYLE);
    clone_clipped_row(&row, width)
}

fn options_title(stage: ModelPickerStage) -> &'static str {
    match stage {
        ModelPickerStage::Fast => "Fast mode",
        ModelPickerStage::Model | ModelPickerStage::Effort => "Effort",
    }
}

fn options_empty_text(stage: ModelPickerStage) -> &'static str {
    match stage {
        ModelPickerStage::Fast => "no matching mode",
        ModelPickerStage::Model | ModelPickerStage::Effort => "no matching effort",
    }
}

fn compose_header_row(theme: &RenderTheme, projection: ModelMenuProjection<'_>, width: u16) -> String {
    let mut row = String::new();
    append_header_title(theme, &mut row, projection.filtered_item_count());

    let tabs = ProviderTabs::build(projection.items);
    let active_index = provider_filter_index(projection.provider_filter());
    let active_position = tabs.active_position(active_index);
    let title_width = visible_width_ignoring_ansi(&row);
    if title_width + 2 + provider_tab_width(active_index, active_index) > usize::from(width) {
        row.push_str("  ");
        append_provider_tab_at(theme, &mut row, active_index, active_index);
        return clone_clipped_row(&row, width);
    }

    let mut start = active_position;
    let mut end = active_position + 1;
    loop {
        let mut expanded = false;
        if end < tabs.len
            && title_width + 2 + provider_range_width(&tabs, start, end + 1, active_index) <= usize::from(width)
        {
            end += 1;
            expanded = true;
        }
        if start > 0
            && title_width + 2 + provider_range_width(&tabs, start - 1, end, active_index) <= usize::from(width)
        {
            start -= 1;
            expanded = true;
        }
        if !expanded {
            break;
        }
    }

    row.push_str("  ");
    if start > 0 {
        append_provider_overflow_marker(theme, &mut row);
        row.push_str("  ");
    }
    for (offset, &index) in tabs.indices[start..end].iter().enumerate() {
        if offset > 0 {
            row.push_str("  ");
        }
        append_provider_tab_at(theme, &mut row, index, active_index);
    }
    if end < tabs.len {
        row.push_str("  ");
        append_provider_overflow_marker(theme, &mut row);
    }
    clone_clipped_row(&row, width)
}

fn append_header_title(theme: &RenderTheme, row: &mut String, count: usize) {
    row.push_str(&theme.selected_completion_style);
    row.push_str(&format!("Models {count}"));
    row.push_str(RESET_STYLE);
}

fn append_provider_tab(theme: &RenderTheme, row: &mut String, label: &str, active: bool) {
    row.push_str(if active {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });
    if active {
        row.push('[');
    }
    row.push_str(label);
    if active {
        row.push(']');
    }
    row.push_str(RESET_STYLE);
}

fn append_provider_tab_at(theme: &RenderTheme, row: &mut String, index: usize, active_index: usize) {
    append_provider_tab(theme, row, provider_tab_label(index), index == active_index);
}

fn append_provider_overflow_marker(theme: &RenderTheme, row: &mut String) {
    row.push_str(&theme.dim_style);
    row.push('…');
    row.push_str(RESET_STYLE);
}

fn provider_tab_label(index: usize) -> &'static str {
    provider_tab_label_for_filter(ModelProviderFilter::ALL[index.min(MODEL_PROVIDER_FILTER_COUNT - 1)])
}

fn provider_tab_label_for_filter(filter: ModelProviderFilter) -> &'static str {
    match filter {
        ModelProviderFilter::All => "All",
        ModelProviderFilter::Anthropic => "Anthropic",
        ModelProviderFilter::OpenAi => "OpenAI",
        ModelProviderFilter::Xai => "xAI",
        ModelProviderFilter::Zai => "Z.AI",
        ModelProviderFilter::Others => "Others",
    }
}

fn provider_filter_index(filter: ModelProviderFilter) -> usize {
    match filter {
        ModelProviderFilter::All => 0,
        ModelProviderFilter::Anthropic => 1,
        ModelProviderFilter::OpenAi => 2,
        ModelProviderFilter::Xai => 3,
        ModelProviderFilter::Zai => 4,
        ModelProviderFilter::Others => 5,
    }
}

fn provider_tab_width(index: usize, active_index: usize) -> usize {
    let active_padding = usize::from(index == active_index) * 2;
    visible_width(provider_tab_label(index)) + active_padding
}

fn provider_range_width(tabs: &ProviderTabs, start: usize, end: usize, active_index: usize) -> usize {
    let mut width = if start > 0 { 3 } else { 0 };
    for (offset, &index) in tabs.indices[start..end].iter().enumerate() {
        if offset > 0 {
            width += 2;
        }
        width += provider_tab_width(index, active_index);
    }
    if end < tabs.len {
        width += 3;
    }
    width
}

fn model_provider_filter_available(items: &[ModelMenuItem], filter: ModelProviderFilter) -> bool {
    if filter == ModelProviderFilter::All {
        return true;
    }
    let mut seen = [false; MODEL_PROVIDER_FILTER_COUNT];
    for item in items {
        seen[provider_filter_index(provider_filter_for_provider(item.provider()))] = true;
    }
    let specific_count = seen[1..].iter().filter(|available| **available).count();
    specific_count > 1 && seen[provider_filter_index(filter)]
}

fn provider_filter_for_provider(provider: &str) -> ModelProviderFilter {
    if provider.eq_ignore_ascii_case("anthropic") {
        ModelProviderFilter::Anthropic
    } else if provider.eq_ignore_ascii_case("openai") {
        ModelProviderFilter::OpenAi
    } else if provider.eq_ignore_ascii_case("xai") {
        ModelProviderFilter::Xai
    } else if provider.eq_ignore_ascii_case("zai") {
        ModelProviderFilter::Zai
    } else {
        ModelProviderFilter::Others
    }
}

fn model_facts_column(projection: ModelMenuProjection<'_>, width: u16) -> Option<usize> {
    let indent_width = if width <= 2 { 0 } else { 2 };
    let content_width = usize::from(width);
    let facts_width = projection
        .items
        .iter()
        .map(|item| compact_facts_width(&item.capabilities))
        .max()
        .unwrap_or(0);
    if facts_width == 0 || content_width < indent_width + 8 + 2 + facts_width {
        return None;
    }
    Some(content_width - facts_width)
}

fn compose_title_row(
    theme: &RenderTheme,
    item: &ModelMenuItem,
    selected: bool,
    facts_column: Option<usize>,
    width: u16,
) -> String {
    let mut row = String::new();
    let indent_width = if width <= 2 { 0 } else { 2 };
    if indent_width > 0 {
        row.push_str("  ");
    }
    row.push_str(if selected {
        &theme.selected_completion_style
    } else {
        &theme.dim_style
    });

    let mut facts = String::new();
    append_compact_facts(&mut facts, &item.capabilities);

    let prefix_width = visible_width_ignoring_ansi(&row);
    let content_width = usize::from(width);
    let facts_start = facts_column.unwrap_or(content_width);
    let show_facts = !facts.is_empty() && facts_start >= prefix_width + 8 + 2;
    let id_budget = if show_facts {
        facts_start - prefix_width - 2
    } else {
        content_width.saturating_sub(prefix_width)
    };
    append_single_line_middle_ellipsized(&mut row, item.id.as_str(), id_budget);
    if selected {
        row.push_str(RESET_STYLE);
    }

    if show_facts {
        append_spaces_to_column(&mut row, facts_start);
        row.push_str(&theme.dim_style);
        append_single_line_ellipsized(&mut row, &facts, content_width - facts_start);
        row.push_str(RESET_STYLE);
    }
    row
}

fn append_compact_facts(facts: &mut String, capabilities: &Capabilities) {
    if let Some(tokens) = capabilities.context_window() {
        append_token_fact(facts, tokens.get(), "context");
    }
    if let Some(tokens) = capabilities.max_output_tokens() {
        append_token_fact(facts, tokens.get(), "output");
    }
    if capabilities.intrinsic_fast() {
        append_metadata_fact(facts, "Fast");
    }
    if capabilities.features().fast_mode {
        append_metadata_fact(facts, "Fast mode");
    }
    if capabilities.features().premium_latency
        == trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
    {
        append_metadata_fact(facts, "Ultra mode");
    }
}

fn compact_facts_width(capabilities: &Capabilities) -> usize {
    let mut facts = String::new();
    append_compact_facts(&mut facts, capabilities);
    visible_width(&facts)
}

fn append_token_fact(text: &mut String, tokens: u32, suffix: &str) {
    append_metadata_fact(text, &format_token_fact(tokens, suffix));
}

fn format_token_fact(tokens: u32, suffix: &str) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        return format!("{}M {suffix}", tokens / 1_000_000);
    }
    if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        return format!("{}K {suffix}", tokens / 1_000);
    }
    format!("{tokens} {suffix}")
}

fn append_metadata_fact(text: &mut String, fact: &str) {
    if !text.is_empty() {
        text.push_str(" · ");
    }
    text.push_str(fact);
}

fn compose_state_row(theme: &RenderTheme, projection: ModelMenuProjection<'_>, width: u16) -> String {
    let text = match projection.load_state {
        ModelMenuLoadState::Loading => "Loading models…",
        ModelMenuLoadState::Failed => {
            retryable_failure_text(projection.catalog_state.failure).unwrap_or("Unable to load models.")
        }
        ModelMenuLoadState::Ready if projection.items.is_empty() => "No models available.",
        ModelMenuLoadState::Ready => "No models found.",
    };
    compose_dimmed_row(theme, text, width)
}

fn loaded_catalog_status_text(state: ModelMenuCatalogState) -> Option<&'static str> {
    if let Some(text) = retryable_failure_text(state.failure) {
        return Some(text);
    }
    if state.private_models_hidden {
        let Some(reason) = state.public_only_reason else {
            return Some("Using the public model catalog.");
        };
        return Some(match reason {
            CatalogPublicOnlyReason::NoCredential => {
                "Using the public model catalog; sign in or use an API key for team-private models."
            }
            CatalogPublicOnlyReason::TrogonaiLoginTeamRequired => "Choose a Vercel team to load its private models.",
            CatalogPublicOnlyReason::TrogonaiLoginRefreshRequired => {
                "Vercel sign-in must refresh before team-private models can load."
            }
            CatalogPublicOnlyReason::CredentialRefreshRequired => {
                "Sign-in must refresh before private models can load."
            }
            CatalogPublicOnlyReason::CredentialRefreshFailed => {
                "Vercel sign-in refresh failed; using the public model catalog."
            }
            CatalogPublicOnlyReason::AuthenticatedCredentialRejected => {
                "Your Gateway credential was rejected; using the public model catalog."
            }
            CatalogPublicOnlyReason::ChatgptSubscription => {
                "Using the public model catalog; ChatGPT subscription credentials do not load private Gateway models."
            }
            CatalogPublicOnlyReason::GrokSubscription => {
                "Using the public model catalog; Grok subscription credentials do not load private Gateway models."
            }
        });
    }
    if state.access_level != Some(AccessLevel::Authenticated) {
        return None;
    }
    let Some(source) = state.source else {
        return Some("Using an authenticated AI Gateway catalog.");
    };
    Some(match source {
        CredentialSource::TrogonaiLogin => "Gateway catalog: authenticated with trogonai-agent login.",
        CredentialSource::AiGatewayApiKey => "Note: Gateway catalog is authenticated with an API key",
        CredentialSource::VercelOidcToken => "Gateway catalog: authenticated with the Vercel session.",
        CredentialSource::StoredKey => "Gateway catalog: authenticated with the stored API key.",
        CredentialSource::ChatgptSubscription => "Codex catalog: authenticated with a subscription.",
        CredentialSource::GrokSubscription => "Grok catalog: authenticated with a subscription.",
        CredentialSource::HostManaged => "Provider catalog: authentication is managed by the host.",
        CredentialSource::Configured => "Provider catalog: models from profile settings.",
    })
}

fn retryable_failure_text(failure: Option<ModelMenuFailure>) -> Option<&'static str> {
    let value = failure?;
    if !value.retryable {
        return None;
    }
    Some(match value.category {
        FailureCategory::RateLimited => "AI Gateway rate limited model discovery; trogonai retries automatically.",
        FailureCategory::Transport | FailureCategory::GatewayUnavailable => {
            "Could not reach AI Gateway; trogonai retries automatically."
        }
        FailureCategory::Authentication
        | FailureCategory::Cancellation
        | FailureCategory::MalformedResponse
        | FailureCategory::HttpStatus
        | FailureCategory::ResourceExhausted
        | FailureCategory::Runtime => "Could not refresh model catalog; trogonai retries automatically.",
    })
}

fn compose_dimmed_row(theme: &RenderTheme, text: &str, width: u16) -> String {
    let mut row = String::from(&theme.dim_style);
    append_single_line_ellipsized(&mut row, text, usize::from(width));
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

#[cfg(test)]
mod effort_budget_tests;
