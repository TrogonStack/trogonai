//! The live model catalog, its picker projection, and capability lookups.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use trogonai_harness_auth::{CatalogAccess, CatalogAuthority, CatalogPublicOnly, CatalogPublicOnlyReason};
use trogonai_harness_gateway::{
    AccessLevel, AccessMetadata, Cancelled, CancelledError, Capabilities, CapabilityResolver, CatalogEntry,
    CatalogFailure, CatalogOutcome, CatalogRequest, CatalogTrail, CatalogView, FailedOutcome, FailureCategory,
    FallbackCapabilities, GatewayMetadata, LookupOutcome, Provenance,
};
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_input::model_query::{ModelMatch, ModelQuery};
use trogonai_harness_input::{MODEL_PICKER_FAST_OPTIONS, ModelPickerStage, matching_labels};
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_types::{Credential, CredentialSource, HttpStatus, MenuStep, ModelId, ReasoningEffort, Window};

pub use crate::constants::MODEL_PROVIDER_FILTER_COUNT;
use crate::constants::{
    BACKOFF_BASE, BACKOFF_CAP, FAILED_CATALOG_RETRY_WAIT, FAST_OPTION_INDEX, PICKER_REOPEN_FLOOR, QUERY_CAPACITY,
    RETRY_DELAY,
};

fn failure_backoff(streak: u32) -> Duration {
    match streak {
        0 => RETRY_DELAY,
        streak => BACKOFF_BASE
            .saturating_mul(1_u32 << (streak - 1).min(16))
            .min(BACKOFF_CAP),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadTrigger {
    Warmup,
    Activity,
    PickerOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ModelCacheState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Copy, Default)]
struct CacheOutcome {
    loaded: Option<Provenance>,
    last_failure: Option<FailedOutcome>,
}

#[derive(Debug, Clone)]
enum OwnedCatalogAccess {
    PublicOnly(CatalogPublicOnly),
    Authenticated {
        source: CredentialSource,
        credential: Credential,
        team_context: Option<String>,
        account_id: Option<String>,
        authority: CatalogAuthority,
    },
    HostManaged,
}

impl OwnedCatalogAccess {
    fn new(access: CatalogAccess<'_>) -> Self {
        match access {
            CatalogAccess::PublicOnly(reason) => Self::PublicOnly(reason),
            CatalogAccess::Authenticated {
                source,
                credential,
                team_context,
                account_id,
                authority,
            } => Self::Authenticated {
                source,
                credential: credential.clone(),
                team_context: team_context.map(str::to_owned),
                account_id: account_id.map(str::to_owned),
                authority,
            },
            CatalogAccess::HostManaged => Self::HostManaged,
        }
    }

    fn borrowed(&self) -> CatalogAccess<'_> {
        match self {
            Self::PublicOnly(reason) => CatalogAccess::PublicOnly(*reason),
            Self::Authenticated {
                source,
                credential,
                team_context,
                account_id,
                authority,
            } => CatalogAccess::Authenticated {
                source: *source,
                credential,
                team_context: team_context.as_deref(),
                account_id: account_id.as_deref(),
                authority: *authority,
            },
            Self::HostManaged => CatalogAccess::HostManaged,
        }
    }
}

/// A catalog provider that observes cancellation while a load is in flight.
///
/// The lower-level gateway [`trogonai_harness_gateway::CatalogSource`] predates the app runtime
/// and has no cancellation argument.
pub trait ModelCatalogSource: Send + Sync {
    /// Fetches one catalog request.
    ///
    /// # Errors
    ///
    /// Returns the classified catalog failure. Implementations must return a
    /// cancellation failure after `cancel` is set.
    fn fetch(&self, request: &CatalogRequest<'_>, cancel: &CancelToken) -> Result<Vec<CatalogEntry>, CatalogFailure>;

    /// How long a fetched catalog stays current, when it goes stale at all.
    fn refresh_interval(&self) -> Option<Duration> {
        None
    }
}

/// Whether the picker is waiting, usable, or unavailable.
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

/// A failure shown by the model picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelMenuFailure {
    /// What failed.
    pub category: FailureCategory,
    /// Whether trying again may work.
    pub retryable: bool,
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

    const fn index(self) -> usize {
        self as usize
    }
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

/// The model picker's owned view of the cache.
#[derive(Debug, Default)]
pub struct ModelMenu {
    /// Whether the picker is open.
    pub active: bool,
    /// Whether rows can currently be selected.
    pub load_state: ModelMenuLoadState,
    /// Why the visible catalog may be incomplete.
    pub catalog_state: ModelMenuCatalogState,
    /// Snapshot in catalog order.
    pub items: Vec<ModelMenuItem>,
    provider_index: usize,
    /// Selected row within the filtered projection.
    pub selected_index: usize,
    /// First displayed row within the filtered projection.
    pub window_start: usize,
    query: String,
    options: Option<PendingModelOptions>,
}

impl ModelMenu {
    /// Replaces every staged model choice with the current model's effort menu.
    pub fn open_effort(
        &mut self,
        model: ModelId,
        efforts: Vec<ReasoningEffort>,
        current: ReasoningEffort,
        inline: bool,
    ) {
        let highlight = efforts.iter().position(|effort| effort == &current).unwrap_or(0);
        let current = efforts.get(highlight).cloned().unwrap_or(current);
        *self = Self {
            active: true,
            load_state: ModelMenuLoadState::Ready,
            options: Some(PendingModelOptions {
                model,
                efforts,
                supports_fast: false,
                stage: ModelPickerStage::Effort,
                effort: None,
                highlight,
                query: String::new(),
                purpose: OptionsPurpose::Effort { current, inline },
            }),
            ..Self::default()
        };
    }

    /// Whether the menu changes only the current model's effort.
    #[must_use]
    pub fn effort_only(&self) -> bool {
        self.options
            .as_ref()
            .is_some_and(|options| matches!(options.purpose, OptionsPurpose::Effort { .. }))
    }

    /// Whether the effort menu is attached to a draft command.
    #[must_use]
    pub fn effort_inline(&self) -> bool {
        self.options
            .as_ref()
            .is_some_and(|options| matches!(options.purpose, OptionsPurpose::Effort { inline: true, .. }))
    }

    /// The query of the question being asked: the model filter, or the
    /// filter over the picked model's effort or speed choices.
    #[must_use]
    pub fn query(&self) -> &str {
        self.options.as_ref().map_or(&self.query, |options| &options.query)
    }

    /// Which question the menu is asking.
    #[must_use]
    pub fn stage(&self) -> ModelPickerStage {
        self.options
            .as_ref()
            .map_or(ModelPickerStage::Model, |options| options.stage)
    }

    /// The effort or speed question for a picked model, when one is showing.
    #[must_use]
    pub fn options_view(&self) -> Option<ModelMenuOptionsView<'_>> {
        let options = self.options.as_ref()?;
        let labels = options.matching_labels();
        let selected_index = options.highlight % labels.len().max(1);
        Some(ModelMenuOptionsView {
            model: &options.model,
            stage: options.stage,
            labels,
            selected_index,
            current: match &options.purpose {
                OptionsPurpose::Model => None,
                OptionsPurpose::Effort { current, .. } => Some(current.display_label()),
            },
        })
    }

    /// Selected provider tab, as a raw index into the tab list.
    #[must_use]
    pub const fn provider_index(&self) -> usize {
        self.provider_index
    }

    /// Replaces the query and returns selection to the first row.
    ///
    /// While an effort or speed question is showing, the query filters that
    /// question's choices and leaves the model filter as it was, so stepping
    /// back lands on the same model rows.
    pub fn set_query(&mut self, query: &str) {
        let query = trogonai_harness_text::boundary::prefix_by_bytes(query, QUERY_CAPACITY);
        if let Some(options) = self.options.as_mut() {
            options.query.clear();
            options.query.push_str(query);
            options.highlight = 0;
            return;
        }
        self.query.clear();
        self.query.push_str(query);
        self.selected_index = 0;
        self.window_start = 0;
    }

    /// Current provider tab.
    #[must_use]
    pub fn provider_filter(&self) -> ModelProviderFilter {
        ModelProviderFilter::ALL[self.provider_index.min(MODEL_PROVIDER_FILTER_COUNT - 1)]
    }

    /// Number of rows admitted by the current tab and query.
    #[must_use]
    pub fn filtered_item_count(&self) -> usize {
        model_menu_filtered_item_count(&self.items, self.provider_filter(), self.query())
    }

    /// Row at one display index after filtering.
    #[must_use]
    pub fn item_at(&self, display_index: usize) -> Option<&ModelMenuItem> {
        model_menu_item_at(&self.items, self.provider_filter(), self.query(), display_index)
    }

    /// Moves one visible row, wrapping at both ends.
    pub fn move_visible_items(&mut self, step: MenuStep, visible_items: u16) -> bool {
        if let Some(options) = self.options.as_mut() {
            return options.move_highlight(step);
        }
        let item_count = self.filtered_item_count();
        if !self.active || self.load_state != ModelMenuLoadState::Ready || item_count == 0 {
            return false;
        }
        self.selected_index = step
            .wrapping_from(self.selected_index, item_count)
            .expect("a non-empty list has a row");
        self.window_start =
            Window::scrolled_to(self.window_start, item_count, self.selected_index, visible_items.max(1)).start();
        true
    }

    /// Moves one provider tab, wrapping at both ends.
    ///
    /// Tabs that would show no rows for this catalog are skipped, so a picker
    /// with models from only one named provider does not offer empty tabs.
    pub fn move_provider(&mut self, step: MenuStep) -> bool {
        if !self.active || self.load_state != ModelMenuLoadState::Ready || self.options.is_some() {
            return false;
        }
        if MODEL_PROVIDER_FILTER_COUNT <= 1 {
            return false;
        }
        let current = self.provider_index.min(MODEL_PROVIDER_FILTER_COUNT - 1);
        let direction: i32 = match step {
            MenuStep::Next => 1,
            MenuStep::Previous => -1,
        };
        let mut next = current as i32;
        for _ in 0..MODEL_PROVIDER_FILTER_COUNT {
            next += direction;
            if next < 0 {
                next = MODEL_PROVIDER_FILTER_COUNT as i32 - 1;
            }
            if next >= MODEL_PROVIDER_FILTER_COUNT as i32 {
                next = 0;
            }
            let filter = ModelProviderFilter::ALL[next as usize];
            if !model_provider_filter_available(&self.items, filter) {
                continue;
            }
            if next as usize == current {
                return false;
            }
            self.provider_index = next as usize;
            self.selected_index = 0;
            self.window_start = 0;
            return true;
        }
        false
    }

    /// Selected model, when the picker is active and ready.
    #[must_use]
    pub fn selected_model(&self) -> Option<ModelId> {
        if !self.active || self.load_state != ModelMenuLoadState::Ready {
            return None;
        }
        self.item_at(self.selected_index).map(|item| item.id.clone())
    }

    /// Answers the question the menu is asking with its highlighted row.
    ///
    /// A model that offers effort or Fast choices moves on to those questions
    /// instead of being chosen, mirroring the stages `/model` steps through.
    /// Nothing is chosen until the last question is answered.
    pub fn accept(&mut self) -> ModelMenuStep {
        if !self.active {
            return ModelMenuStep::NothingSelected;
        }
        let Some(options) = self.options.as_mut() else {
            if self.load_state != ModelMenuLoadState::Ready {
                return ModelMenuStep::NothingSelected;
            }
            let Some(item) = self.item_at(self.selected_index) else {
                return ModelMenuStep::NothingSelected;
            };
            return match PendingModelOptions::begin(item) {
                Some(options) => {
                    self.options = Some(options);
                    ModelMenuStep::Advanced
                }
                None => ModelMenuStep::Chosen(ModelMenuChoice::ModelOnly(item.id.clone())),
            };
        };
        options.accept()
    }

    /// Steps back from an effort or speed question to the one before it.
    ///
    /// Returns false on the model list, which has nothing before it.
    pub fn step_back(&mut self) -> bool {
        let Some(options) = self.options.as_mut() else {
            return false;
        };
        if matches!(options.purpose, OptionsPurpose::Effort { .. }) {
            return false;
        }
        if options.stage == ModelPickerStage::Fast && !options.efforts.is_empty() {
            options.enter(ModelPickerStage::Effort);
        } else {
            self.options = None;
        }
        true
    }

    fn restore_position(&mut self, provider_index: usize, selected: Option<&ModelId>, window_start: usize) {
        let filter = ModelProviderFilter::ALL[provider_index.min(MODEL_PROVIDER_FILTER_COUNT - 1)];
        if !model_provider_filter_available(&self.items, filter) {
            return;
        }
        self.provider_index = provider_index;
        let position = selected.and_then(|id| model_menu_display_index(&self.items, filter, &self.query, id));
        if let Some(position) = position {
            self.selected_index = position;
            self.window_start = window_start.min(position);
        }
    }

    fn clear_snapshot(&mut self) {
        self.items.clear();
        self.provider_index = 0;
        self.selected_index = 0;
        self.window_start = 0;
    }
}

/// What answering the menu's current question did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMenuStep {
    /// No row could be chosen, so the menu keeps asking.
    NothingSelected,
    /// The picked model offers effort or Fast choices, which are asked next.
    Advanced,
    /// Every question is answered; the choice is ready to apply as a whole.
    Chosen(ModelMenuChoice),
}

/// A finished choice from the model menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelMenuChoice {
    /// Only the current model reasoning preference changes.
    EffortOnly {
        /// Model whose capabilities admitted the choice.
        model: ModelId,
        /// Exact chosen capability name or default.
        effort: ReasoningEffort,
    },
    /// A model with no effort or Fast choices: effort and speed stay as the
    /// session has them.
    ModelOnly(ModelId),
    /// A model chosen together with the options it was asked about.
    WithOptions {
        /// The picked model.
        model: ModelId,
        /// The effort answered, or `None` when the model offered no levels.
        effort: Option<ReasoningEffort>,
        /// The speed answered, or `None` when the model has no Fast mode.
        fast_mode: Option<bool>,
    },
}

/// The effort or speed question showing for a picked model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMenuOptionsView<'a> {
    /// The model the question is about.
    pub model: &'a ModelId,
    /// Which question is showing.
    pub stage: ModelPickerStage,
    /// Choices admitted by the question's query, in offer order.
    pub labels: Vec<&'a str>,
    /// Current level, independently of the highlighted row.
    pub current: Option<&'a str>,
    /// Highlighted row within `labels`.
    pub selected_index: usize,
}

/// A catalog model whose reasoning effort and speed are still being chosen.
///
/// Held apart from the model list so that leaving part way, by Escape or a
/// second Ctrl+P, drops it with the menu and writes no preference at all.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingModelOptions {
    purpose: OptionsPurpose,
    model: ModelId,
    efforts: Vec<ReasoningEffort>,
    supports_fast: bool,
    stage: ModelPickerStage,
    effort: Option<ReasoningEffort>,
    highlight: usize,
    query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OptionsPurpose {
    Model,
    Effort { current: ReasoningEffort, inline: bool },
}

impl PendingModelOptions {
    fn begin(item: &ModelMenuItem) -> Option<Self> {
        let efforts = item.capabilities.reasoning().options();
        let supports_fast = item.capabilities.features().fast_mode;
        let stage = if !efforts.is_empty() {
            ModelPickerStage::Effort
        } else if supports_fast {
            ModelPickerStage::Fast
        } else {
            return None;
        };
        let mut options = Self {
            purpose: OptionsPurpose::Model,
            model: item.id.clone(),
            efforts,
            supports_fast,
            stage,
            effort: None,
            highlight: 0,
            query: String::new(),
        };
        options.enter(stage);
        Some(options)
    }

    /// Shows `stage` with an empty query, highlighting the effort already
    /// answered when stepping back, and Fast first as `/model` does.
    fn enter(&mut self, stage: ModelPickerStage) {
        self.stage = stage;
        self.query.clear();
        self.highlight = match stage {
            ModelPickerStage::Model => 0,
            ModelPickerStage::Effort => self
                .effort
                .as_ref()
                .and_then(|chosen| self.efforts.iter().position(|effort| effort == chosen))
                .unwrap_or(0),
            ModelPickerStage::Fast => FAST_OPTION_INDEX,
        };
    }

    fn trimmed_query(&self) -> &str {
        self.query.trim_matches([' ', '\t'])
    }

    fn matching_efforts(&self) -> Vec<&ReasoningEffort> {
        let query = self.trimmed_query();
        self.efforts
            .iter()
            .filter(|effort| query.is_empty() || contains_ignore_case(effort.display_label(), query))
            .collect()
    }

    fn matching_labels(&self) -> Vec<&str> {
        match self.stage {
            ModelPickerStage::Model => Vec::new(),
            ModelPickerStage::Effort => self
                .matching_efforts()
                .into_iter()
                .map(ReasoningEffort::display_label)
                .collect(),
            ModelPickerStage::Fast => matching_labels(&self.query, MODEL_PICKER_FAST_OPTIONS).collect(),
        }
    }

    fn move_highlight(&mut self, step: MenuStep) -> bool {
        let Some(next) = step.wrapping_from(self.highlight, self.matching_labels().len()) else {
            return false;
        };
        self.highlight = next;
        true
    }

    fn selected_effort(&self) -> Option<ReasoningEffort> {
        let query = self.trimmed_query();
        if matches!(self.purpose, OptionsPurpose::Model)
            && let Ok(exact) = query.parse::<ReasoningEffort>()
            && !query.is_empty()
            && self.efforts.contains(&exact)
        {
            return Some(exact);
        }
        let matching = self.matching_efforts();
        matching
            .get(self.highlight % matching.len().max(1))
            .map(|effort| (*effort).clone())
    }

    fn selected_fast_mode(&self) -> Option<bool> {
        let query = self.trimmed_query();
        if let Some(index) = MODEL_PICKER_FAST_OPTIONS
            .iter()
            .position(|label| label.eq_ignore_ascii_case(query))
        {
            return Some(index == FAST_OPTION_INDEX);
        }
        let matching: Vec<_> = matching_labels(&self.query, MODEL_PICKER_FAST_OPTIONS).collect();
        let label = matching.get(self.highlight % matching.len().max(1))?;
        Some(*label == MODEL_PICKER_FAST_OPTIONS[FAST_OPTION_INDEX])
    }

    fn accept(&mut self) -> ModelMenuStep {
        match self.stage {
            ModelPickerStage::Model => ModelMenuStep::NothingSelected,
            ModelPickerStage::Effort => {
                let Some(effort) = self.selected_effort() else {
                    return ModelMenuStep::NothingSelected;
                };
                if matches!(self.purpose, OptionsPurpose::Effort { .. }) {
                    return ModelMenuStep::Chosen(ModelMenuChoice::EffortOnly {
                        model: self.model.clone(),
                        effort,
                    });
                }
                self.effort = Some(effort);
                if self.supports_fast {
                    self.enter(ModelPickerStage::Fast);
                    return ModelMenuStep::Advanced;
                }
                ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
                    model: self.model.clone(),
                    effort: self.effort.clone(),
                    fast_mode: None,
                })
            }
            ModelPickerStage::Fast => {
                let Some(fast_mode) = self.selected_fast_mode() else {
                    return ModelMenuStep::NothingSelected;
                };
                ModelMenuStep::Chosen(ModelMenuChoice::WithOptions {
                    model: self.model.clone(),
                    effort: self.effort.clone(),
                    fast_mode: Some(fast_mode),
                })
            }
        }
    }
}

/// Counts rows admitted by a provider tab and query.
#[must_use]
pub fn model_menu_filtered_item_count(
    items: &[ModelMenuItem],
    provider_filter: ModelProviderFilter,
    query: &str,
) -> usize {
    let query = ModelQuery::new(query);
    items
        .iter()
        .filter(|item| model_menu_item_match(item, provider_filter, &query) != ModelMatch::None)
        .count()
}

/// Returns one admitted row, ranking closer matches first and ties in catalog order.
#[must_use]
pub fn model_menu_item_at<'a>(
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

fn model_menu_display_index(
    items: &[ModelMenuItem],
    provider_filter: ModelProviderFilter,
    query: &str,
    id: &ModelId,
) -> Option<usize> {
    let position = items.iter().position(|item| &item.id == id)?;
    let query = ModelQuery::new(query);
    let target = model_menu_item_match(&items[position], provider_filter, &query);
    if target == ModelMatch::None {
        return None;
    }
    Some(
        items
            .iter()
            .enumerate()
            .filter(|(index, item)| {
                let rank = model_menu_item_match(item, provider_filter, &query);
                rank > target || (rank == target && *index < position)
            })
            .count(),
    )
}

/// Maps a provider label to the picker tab it belongs on.
#[must_use]
pub fn provider_filter_for_provider(provider: &str) -> ModelProviderFilter {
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

/// Whether a provider tab should be shown for this catalog.
///
/// The All tab is always available. A named tab appears only when the catalog
/// spans more than one specific provider and that provider is present.
#[must_use]
pub fn model_provider_filter_available(items: &[ModelMenuItem], filter: ModelProviderFilter) -> bool {
    if filter == ModelProviderFilter::All {
        return true;
    }
    let mut seen = [false; MODEL_PROVIDER_FILTER_COUNT];
    for item in items {
        seen[provider_filter_for_provider(item.provider()).index()] = true;
    }
    let specific_count = seen[1..].iter().filter(|&&available| available).count();
    specific_count > 1 && seen[filter.index()]
}

fn provider_matches_filter(provider: &str, filter: ModelProviderFilter) -> bool {
    match filter {
        ModelProviderFilter::All => true,
        ModelProviderFilter::Anthropic
        | ModelProviderFilter::OpenAi
        | ModelProviderFilter::Xai
        | ModelProviderFilter::Zai => provider_filter_for_provider(provider) == filter,
        ModelProviderFilter::Others => !matches!(
            provider_filter_for_provider(provider),
            ModelProviderFilter::Anthropic
                | ModelProviderFilter::OpenAi
                | ModelProviderFilter::Xai
                | ModelProviderFilter::Zai
        ),
    }
}

#[derive(Debug, Default)]
struct SharedState {
    generation: u64,
    catalog: Vec<CatalogEntry>,
    state: ModelCacheState,
    completion_pending: bool,
    in_flight: bool,
    failure_streak: u32,
    last_attempt: Duration,
    requested_access: Option<AccessMetadata>,
    outcome: CacheOutcome,
    trail: Option<CatalogTrail>,
}

type Shared = Arc<(Mutex<SharedState>, Condvar)>;

/// Why the last catalog load failed, as the trace report shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCacheTraceFailure {
    /// Failure class.
    pub category: FailureCategory,
    /// Whether another attempt may succeed.
    pub retryable: bool,
    /// Gateway status, when the failure carried one.
    pub http_status: Option<HttpStatus>,
    /// Whether the credential was dropped along the way.
    pub anonymous_fallback: bool,
}

/// Catalog cache facts the trace report shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCacheTrace {
    /// Cache state name.
    pub state: &'static str,
    /// Models held.
    pub entries: usize,
    /// Time since the last load attempt began, once one has.
    pub since_last_attempt: Option<Duration>,
    /// The last load failure, if the last attempt failed.
    pub failure: Option<ModelCacheTraceFailure>,
}

/// A request-side view of the live catalog that can wait without owning the UI cache.
#[derive(Clone)]
pub struct ModelRequestCapabilities {
    shared: Shared,
    clock: Arc<dyn Clock>,
    cancel: CancelToken,
    fallback: FallbackCapabilities,
    generation: u64,
}

/// Runtime owning the asynchronously warmed model catalog.
pub struct ModelCacheRuntime {
    models_path: String,
    clock: Arc<dyn Clock>,
    shared: Shared,
    thread: Option<JoinHandle<()>>,
    cancel: CancelToken,
    fallback: FallbackCapabilities,
    /// Picker projection owned by the UI thread.
    pub menu: ModelMenu,
}

impl std::fmt::Debug for ModelCacheRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelCacheRuntime")
            .field("models_path", &self.models_path)
            .field("menu", &self.menu)
            .finish_non_exhaustive()
    }
}

impl ModelCacheRuntime {
    /// Creates an idle cache for this catalog endpoint.
    #[must_use]
    pub fn new(models_path: impl Into<String>, clock: Arc<dyn Clock>) -> Self {
        Self {
            models_path: models_path.into(),
            clock,
            shared: Arc::new((Mutex::new(SharedState::default()), Condvar::new())),
            thread: None,
            cancel: CancelToken::new(),
            fallback: Capabilities::for_model,
            menu: ModelMenu::default(),
        }
    }

    /// Borrows the current catalog authority for a worker's capability lookups.
    #[must_use]
    pub fn request_capabilities(&self) -> ModelRequestCapabilities {
        let generation = self.shared.0.lock().expect("model cache poisoned").generation;
        ModelRequestCapabilities {
            shared: Arc::clone(&self.shared),
            clock: Arc::clone(&self.clock),
            cancel: self.cancel.clone(),
            fallback: self.fallback,
            generation,
        }
    }

    /// Answers from `fallback` for a model the catalog does not describe.
    ///
    /// The route supplies this, because what may be assumed from a model's
    /// name is true of the families one route publishes and of nothing else.
    #[must_use]
    pub fn with_fallback(mut self, fallback: FallbackCapabilities) -> Self {
        self.fallback = fallback;
        self
    }

    /// Records catalog loads and capability lookups to `trail`.
    #[must_use]
    pub fn with_trail(self, trail: CatalogTrail) -> Self {
        self.shared.0.lock().expect("model cache poisoned").trail = Some(trail);
        self
    }

    /// Cache state for the trace report, taken without waiting on a load.
    #[must_use]
    pub fn trace_snapshot(&self) -> ModelCacheTrace {
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        ModelCacheTrace {
            state: match shared.state {
                ModelCacheState::Idle => "idle",
                ModelCacheState::Loading => "loading",
                ModelCacheState::Ready => "ready",
                ModelCacheState::Failed => "failed",
            },
            entries: shared.catalog.len(),
            since_last_attempt: (!shared.last_attempt.is_zero())
                .then(|| self.clock.elapsed().saturating_sub(shared.last_attempt)),
            failure: shared.outcome.last_failure.map(|failed| ModelCacheTraceFailure {
                category: failed.failure.category,
                retryable: failed.failure.retryable,
                http_status: failed.failure.http_status,
                anonymous_fallback: failed.anonymous_fallback_used,
            }),
        }
    }

    /// Starts a cancellable background warmup when the retry policy admits one.
    pub fn start_warmup(&mut self, source: Arc<dyn ModelCatalogSource>, access: CatalogAccess<'_>) {
        self.spawn_load(source, access, LoadTrigger::Warmup);
    }

    /// Refreshes a stale catalog after user activity without ever waiting.
    ///
    /// Unlike [`Self::start_warmup`], an access change is left to the warmup
    /// path, because replacing the access would join a running fetch.
    pub fn revalidate(&mut self, source: Arc<dyn ModelCatalogSource>, access: CatalogAccess<'_>) {
        self.spawn_load(source, access, LoadTrigger::Activity);
    }

    /// Revalidates for an opened model picker, even when the catalog is fresh,
    /// unless a fetch is in flight or one began under the reopen floor ago.
    pub fn revalidate_for_picker(&mut self, source: Arc<dyn ModelCatalogSource>, access: CatalogAccess<'_>) {
        self.spawn_load(source, access, LoadTrigger::PickerOpen);
    }

    fn spawn_load(&mut self, source: Arc<dyn ModelCatalogSource>, access: CatalogAccess<'_>, trigger: LoadTrigger) {
        if !self.begin_load(access, source.refresh_interval(), trigger) {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let endpoint = self.models_path.clone();
        let cancel = self.cancel.clone();
        let access = OwnedCatalogAccess::new(access);
        let access_metadata = AccessMetadata::of(access.borrowed());
        let spawn = std::thread::Builder::new()
            .name("trogonai-model-catalog".to_owned())
            .spawn(move || {
                let outcome = load_catalog(source.as_ref(), &access, &endpoint, &cancel);
                publish_outcome(&shared, outcome, false);
            });
        match spawn {
            Ok(thread) => self.thread = Some(thread),
            Err(_) => self.mark_failed(FailedOutcome {
                access: access_metadata,
                anonymous_fallback_used: false,
                failure: CatalogFailure {
                    category: FailureCategory::Runtime,
                    http_status: None,
                    retryable: true,
                },
            }),
        }
    }

    /// Loads inline for a cooperative single-threaded host.
    pub fn load_cooperative(&mut self, source: &dyn ModelCatalogSource, access: CatalogAccess<'_>) {
        if !self.begin_load(access, source.refresh_interval(), LoadTrigger::Warmup) {
            return;
        }
        let access = OwnedCatalogAccess::new(access);
        let outcome = load_catalog(source, &access, &self.models_path, &self.cancel);
        publish_outcome(&self.shared, outcome, true);
    }

    fn begin_load(
        &mut self,
        access: CatalogAccess<'_>,
        refresh_interval: Option<Duration>,
        trigger: LoadTrigger,
    ) -> bool {
        self.finish_thread_if_done();
        let requested = AccessMetadata::of(access);
        let mut reused_public = false;
        let access_changed = {
            let (lock, _) = &*self.shared;
            let mut shared = lock.lock().expect("model cache poisoned");
            let changed = shared.state != ModelCacheState::Idle && shared.requested_access != Some(requested);
            if changed
                && shared.state == ModelCacheState::Ready
                && requested.level == AccessLevel::PublicOnly
                && shared
                    .outcome
                    .loaded
                    .is_some_and(|loaded| loaded.access.level == AccessLevel::PublicOnly)
            {
                shared.requested_access = Some(requested);
                if let Some(loaded) = &mut shared.outcome.loaded {
                    *loaded = Provenance {
                        access: requested,
                        anonymous_fallback_used: false,
                        fallback_failure: None,
                    };
                }
                shared.outcome.last_failure = None;
                reused_public = true;
            }
            changed
        };
        if reused_public {
            if self.menu.active {
                let outcome = self.outcome();
                self.menu.catalog_state = model_menu_catalog_state(outcome);
            }
            return false;
        }
        if access_changed && trigger == LoadTrigger::Activity {
            return false;
        }
        if access_changed {
            self.reset();
        }

        let now = self.clock.elapsed();
        let (lock, _) = &*self.shared;
        let mut shared = lock.lock().expect("model cache poisoned");
        let retry_elapsed = now.saturating_sub(shared.last_attempt) >= failure_backoff(shared.failure_streak);
        let should_load = match shared.state {
            _ if shared.in_flight => false,
            ModelCacheState::Idle => true,
            ModelCacheState::Failed => retry_elapsed,
            ModelCacheState::Ready => match shared.outcome.last_failure {
                Some(failure) if failure.failure.retryable => retry_elapsed,
                _ => {
                    let since_attempt = now.saturating_sub(shared.last_attempt);
                    let picker_due = trigger == LoadTrigger::PickerOpen && since_attempt >= PICKER_REOPEN_FLOOR;
                    picker_due || refresh_interval.is_some_and(|interval| since_attempt >= interval)
                }
            },
            ModelCacheState::Loading => false,
        };
        if !should_load {
            return false;
        }
        if shared.state == ModelCacheState::Idle {
            shared.state = ModelCacheState::Loading;
        }
        shared.in_flight = true;
        shared.last_attempt = now;
        shared.requested_access = Some(requested);
        drop(shared);
        self.cancel = CancelToken::new();
        true
    }

    /// Cancels an in-flight load and returns to idle.
    ///
    /// A ready public catalog is retained so an authenticated refresh that
    /// fails can continue to show it.
    pub fn reset(&mut self) {
        self.cancel_and_join();
        self.menu = ModelMenu::default();
        let (lock, _) = &*self.shared;
        let mut shared = lock.lock().expect("model cache poisoned");
        shared.generation = shared.generation.checked_add(1).expect("catalog authority exhausted");
        let preserve_public = shared
            .outcome
            .loaded
            .is_some_and(|loaded| loaded.access.level == AccessLevel::PublicOnly);
        if !preserve_public {
            shared.catalog.clear();
            shared.outcome = CacheOutcome::default();
        }
        shared.state = ModelCacheState::Idle;
        shared.in_flight = false;
        shared.failure_streak = 0;
        shared.completion_pending = false;
        shared.last_attempt = Duration::ZERO;
        shared.requested_access = None;
        self.cancel = CancelToken::new();
    }

    /// Clears the cache after the active provider changed.
    ///
    /// Unlike [`Self::reset`], this never keeps a public fallback catalog
    /// behind, because a provider switch invalidates every model id the picker
    /// was showing.
    pub fn reset_for_provider_change(&mut self) {
        self.reset();
        let (lock, _) = &*self.shared;
        let mut shared = lock.lock().expect("model cache poisoned");
        shared.catalog.clear();
        shared.outcome = CacheOutcome::default();
    }

    /// Installs a catalog that was fetched and validated before publication.
    ///
    /// Ownership transfers without another fetch or allocation round trip.
    pub fn adopt_owned_catalog(&mut self, access: CatalogAccess<'_>, catalog: Vec<CatalogEntry>) {
        self.cancel_and_join();
        self.menu = ModelMenu::default();
        let requested = AccessMetadata::of(access);
        let now = self.clock.elapsed();
        let (lock, condvar) = &*self.shared;
        let mut shared = lock.lock().expect("model cache poisoned");
        shared.generation = shared.generation.checked_add(1).expect("catalog authority exhausted");
        if let Some(trail) = &shared.trail {
            trail.load_adopted(catalog.len());
        }
        shared.catalog = catalog;
        shared.outcome = CacheOutcome {
            loaded: Some(Provenance {
                access: requested,
                anonymous_fallback_used: false,
                fallback_failure: None,
            }),
            last_failure: None,
        };
        shared.state = ModelCacheState::Ready;
        shared.in_flight = false;
        shared.failure_streak = 0;
        shared.completion_pending = true;
        shared.last_attempt = now;
        shared.requested_access = Some(requested);
        drop(shared);
        condvar.notify_all();
        self.cancel = CancelToken::new();
    }

    /// Whether a load is currently running.
    #[must_use]
    pub fn is_loading(&mut self) -> bool {
        self.finish_thread_if_done();
        self.state() == ModelCacheState::Loading
    }

    /// Opens the picker and projects the current cache state.
    pub fn open_menu(&mut self) {
        self.finish_thread_if_done();
        let mut next = ModelMenu {
            active: true,
            ..ModelMenu::default()
        };
        self.refresh_menu(&mut next);
        self.menu = next;
    }

    /// Closes the picker and releases its snapshot.
    pub fn close_menu(&mut self) {
        self.menu = ModelMenu::default();
    }

    /// Replaces the picker query.
    pub fn set_menu_query(&mut self, query: &str) {
        self.menu.set_query(query);
    }

    /// Refreshes an open picker once after a background load settles.
    pub fn poll_load_transition(&mut self) -> bool {
        self.finish_thread_if_done();
        let pending = {
            let (lock, _) = &*self.shared;
            let mut shared = lock.lock().expect("model cache poisoned");
            std::mem::take(&mut shared.completion_pending)
        };
        if pending && self.menu.active {
            let mut menu = std::mem::take(&mut self.menu);
            self.refresh_menu(&mut menu);
            self.menu = menu;
        }
        pending
    }

    /// Whether the last load failed without leaving a usable catalog.
    #[must_use]
    pub fn is_failed(&mut self) -> bool {
        self.finish_thread_if_done();
        self.state() == ModelCacheState::Failed
    }

    /// Cached model identifiers in catalog order.
    #[must_use]
    pub fn snapshot_cached_model_ids(&mut self) -> Option<Vec<ModelId>> {
        self.finish_thread_if_done();
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        (shared.state == ModelCacheState::Ready && !shared.catalog.is_empty())
            .then(|| shared.catalog.iter().map(|entry| entry.id.clone()).collect())
    }

    /// Copies the ready catalog for a turn's immutable capability snapshot.
    #[must_use]
    pub fn snapshot_cached_catalog(&mut self) -> Option<Vec<CatalogEntry>> {
        self.finish_thread_if_done();
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        (shared.state == ModelCacheState::Ready).then(|| shared.catalog.clone())
    }

    /// Gateway metadata for an exact cached model.
    #[must_use]
    pub fn metadata_for_model(&mut self, model: &ModelId) -> Option<GatewayMetadata> {
        self.finish_thread_if_done();
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        if shared.state != ModelCacheState::Ready {
            return None;
        }
        find_catalog_model(&shared.catalog, model).map(CatalogEntry::gateway_metadata)
    }

    /// Exact cached completion for a model id.
    #[must_use]
    pub fn catalog_model_completion(&mut self, model: &str) -> Option<ModelId> {
        self.finish_thread_if_done();
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        if shared.state != ModelCacheState::Ready {
            return None;
        }
        shared
            .catalog
            .iter()
            .find(|entry| entry.id.as_str() == model)
            .map(|entry| entry.id.clone())
    }

    /// Cached completions ranked like the model menu, capped at `limit`.
    #[must_use]
    pub fn model_completions(&mut self, query: &str, limit: usize) -> Vec<ModelId> {
        self.finish_thread_if_done();
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        if shared.state != ModelCacheState::Ready {
            return Vec::new();
        }
        let mut completions = Vec::with_capacity(limit.min(shared.catalog.len()));
        let query = ModelQuery::new(query);
        for rank in ModelMatch::RANKED {
            for entry in &shared.catalog {
                if completions.len() == limit {
                    return completions;
                }
                if query.rank(entry.id.as_str()) == rank {
                    completions.push(entry.id.clone());
                }
            }
        }
        completions
    }

    fn mark_failed(&self, failure: FailedOutcome) {
        publish_outcome(&self.shared, CatalogOutcome::Failed(failure), false);
    }

    fn cancel_and_join(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn finish_thread_if_done(&mut self) {
        let settled = !self.in_flight();
        if settled && let Some(thread) = self.thread.take() {
            let _ = thread.join();
            let (lock, _) = &*self.shared;
            lock.lock().expect("model cache poisoned").completion_pending = true;
        }
    }

    fn refresh_menu(&self, menu: &mut ModelMenu) {
        if !menu.active {
            return;
        }
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        match shared.state {
            ModelCacheState::Idle | ModelCacheState::Loading => {
                menu.clear_snapshot();
                menu.load_state = ModelMenuLoadState::Loading;
            }
            ModelCacheState::Failed => {
                menu.clear_snapshot();
                menu.load_state = ModelMenuLoadState::Failed;
            }
            ModelCacheState::Ready => {
                let shown = (menu.load_state == ModelMenuLoadState::Ready && !menu.items.is_empty())
                    .then(|| (menu.provider_index, menu.selected_model(), menu.window_start));
                hydrate_menu_snapshot(menu, &shared.catalog, self.fallback);
                if let Some((provider_index, selected, window_start)) = shown {
                    menu.restore_position(provider_index, selected.as_ref(), window_start);
                }
            }
        }
        menu.catalog_state = model_menu_catalog_state(shared.outcome);
    }

    /// Whether an initial catalog load or refresh is awaiting publication.
    #[must_use]
    pub fn in_flight(&self) -> bool {
        let (lock, _) = &*self.shared;
        lock.lock().expect("model cache poisoned").in_flight
    }

    fn state(&self) -> ModelCacheState {
        let (lock, _) = &*self.shared;
        lock.lock().expect("model cache poisoned").state
    }

    fn outcome(&self) -> CacheOutcome {
        let (lock, _) = &*self.shared;
        lock.lock().expect("model cache poisoned").outcome
    }
}

impl CapabilityResolver for ModelCacheRuntime {
    fn available(&self, model: &ModelId) -> Capabilities {
        self.request_capabilities().available(model)
    }
    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.request_capabilities().resolve(model)
    }
    fn resolve_for_request(&self, model: &ModelId, cancel: &CancelToken) -> Result<Capabilities, Cancelled> {
        self.request_capabilities().resolve_for_request(model, cancel)
    }
}

impl CapabilityResolver for ModelRequestCapabilities {
    fn available(&self, model: &ModelId) -> Capabilities {
        let (lock, _) = &*self.shared;
        let shared = lock.lock().expect("model cache poisoned");
        if self.cancel.is_cancelled() || shared.generation != self.generation || shared.state != ModelCacheState::Ready
        {
            return (self.fallback)(model.as_str());
        }
        resolve_from_catalog(&shared.catalog, model, self.fallback)
    }

    fn catalog_unavailable(&self) -> bool {
        let shared = self.shared.0.lock().expect("model cache poisoned");
        self.cancel.is_cancelled() || shared.generation != self.generation || shared.state == ModelCacheState::Failed
    }

    fn catalog_ids(&self) -> Option<Vec<ModelId>> {
        let shared = self.shared.0.lock().expect("model cache poisoned");
        if self.cancel.is_cancelled() || shared.generation != self.generation || shared.state != ModelCacheState::Ready
        {
            return None;
        }
        Some(shared.catalog.iter().map(|entry| entry.id.clone()).collect())
    }

    fn note_image_admission(&self, model: &ModelId, support: trogonai_harness_gateway::ImageInputSupport) {
        let shared = self.shared.0.lock().expect("model cache poisoned");
        if shared.generation == self.generation
            && !self.cancel.is_cancelled()
            && let Some(trail) = &shared.trail
        {
            trail.image_admission(model, support);
        }
    }

    fn resolve(&self, model: &ModelId) -> Result<Capabilities, Cancelled> {
        self.resolve_waiting(model, None)
    }

    fn resolve_for_request(&self, model: &ModelId, cancel: &CancelToken) -> Result<Capabilities, Cancelled> {
        let retrying = {
            let (lock, _) = &*self.shared;
            let shared = lock.lock().expect("model cache poisoned");
            if self.cancel.is_cancelled() || cancel.is_cancelled() || shared.generation != self.generation {
                return Err(CancelledError);
            }
            shared.state == ModelCacheState::Failed && shared.in_flight
        };
        if retrying {
            self.resolve_waiting(model, Some(cancel))
        } else {
            Ok(self.available(model))
        }
    }
}

impl ModelRequestCapabilities {
    fn resolve_waiting(&self, model: &ModelId, cancel: Option<&CancelToken>) -> Result<Capabilities, Cancelled> {
        let mut retry_started = None;
        let (lock, settled) = &*self.shared;
        let mut shared = lock.lock().expect("model cache poisoned");
        loop {
            if self.cancel.is_cancelled()
                || cancel.is_some_and(CancelToken::is_cancelled)
                || shared.generation != self.generation
            {
                return Err(CancelledError);
            }
            let retrying = shared.state == ModelCacheState::Failed && shared.in_flight;
            if shared.state == ModelCacheState::Loading || retrying {
                let now = self.clock.elapsed();
                let wait_for_retry =
                    retrying && now.saturating_sub(*retry_started.get_or_insert(now)) < FAILED_CATALOG_RETRY_WAIT;
                if shared.state == ModelCacheState::Loading || wait_for_retry {
                    let (next, _) = settled
                        .wait_timeout(shared, Duration::from_millis(1))
                        .expect("model cache poisoned");
                    shared = next;
                    continue;
                }
            }
            match shared.state {
                ModelCacheState::Ready => {
                    let entry = find_catalog_model(&shared.catalog, model);
                    if entry.is_none()
                        && let Some(trail) = &shared.trail
                    {
                        trail.lookup(model, LookupOutcome::MissingEntry);
                    }
                    return Ok(resolve_from_catalog(&shared.catalog, model, self.fallback));
                }
                ModelCacheState::Idle | ModelCacheState::Failed => {
                    if let Some(trail) = &shared.trail {
                        let outcome = if shared.state == ModelCacheState::Failed {
                            LookupOutcome::CacheFailed
                        } else {
                            LookupOutcome::CacheUnavailable
                        };
                        trail.lookup(model, outcome);
                    }
                    return Ok((self.fallback)(model.as_str()));
                }
                ModelCacheState::Loading => unreachable!("loading waits above"),
            }
        }
    }
}

impl Drop for ModelCacheRuntime {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

fn load_catalog(
    source: &dyn ModelCatalogSource,
    access: &OwnedCatalogAccess,
    endpoint: &str,
    cancel: &CancelToken,
) -> CatalogOutcome {
    let request = CatalogRequest {
        access: access.borrowed(),
        endpoint,
        view: CatalogView::Picker,
    };
    let failure = match source.fetch(&request, cancel) {
        Ok(catalog) => {
            return CatalogOutcome::Loaded {
                catalog,
                provenance: Provenance {
                    access: AccessMetadata::of(request.access),
                    anonymous_fallback_used: false,
                    fallback_failure: None,
                },
            };
        }
        Err(failure) => failure,
    };
    if !failure.allows_public_fallback() {
        return CatalogOutcome::Failed(FailedOutcome {
            access: AccessMetadata::of(request.access),
            anonymous_fallback_used: false,
            failure,
        });
    }
    let Some(public) = request.access.public_fallback_after_rejection() else {
        return CatalogOutcome::Failed(FailedOutcome {
            access: AccessMetadata::of(request.access),
            anonymous_fallback_used: false,
            failure,
        });
    };
    let retry = CatalogRequest {
        access: public,
        endpoint,
        view: CatalogView::Picker,
    };
    match source.fetch(&retry, cancel) {
        Ok(catalog) => CatalogOutcome::Loaded {
            catalog,
            provenance: Provenance {
                access: AccessMetadata::of(public),
                anonymous_fallback_used: true,
                fallback_failure: Some(failure),
            },
        },
        Err(fallback_failure) => CatalogOutcome::Failed(FailedOutcome {
            access: AccessMetadata::of(public),
            anonymous_fallback_used: true,
            failure: fallback_failure,
        }),
    }
}

fn publish_outcome(shared: &Shared, outcome: CatalogOutcome, cooperative: bool) {
    let (lock, settled) = &**shared;
    let mut shared = lock.lock().expect("model cache poisoned");
    shared.in_flight = false;
    match outcome {
        CatalogOutcome::Loaded {
            mut catalog,
            provenance,
        } => {
            let kept_previous = catalog.is_empty() && shared.outcome.loaded.is_some() && !shared.catalog.is_empty();
            if let Some(trail) = &shared.trail {
                trail.load_ready(catalog.len(), &provenance);
            }
            if kept_previous {
                catalog.clear();
                shared.outcome.last_failure = provenance.fallback_failure.map(|failure| FailedOutcome {
                    access: provenance.access,
                    anonymous_fallback_used: provenance.anonymous_fallback_used,
                    failure,
                });
            } else {
                shared.catalog = catalog;
                shared.outcome = CacheOutcome {
                    loaded: Some(provenance),
                    last_failure: None,
                };
            }
            shared.state = ModelCacheState::Ready;
            shared.failure_streak = 0;
        }
        CatalogOutcome::Failed(failure) => {
            let kept_previous = shared.outcome.loaded.is_some() && !shared.catalog.is_empty();
            if let Some(trail) = &shared.trail {
                trail.load_failed(&failure, kept_previous);
            }
            if failure.failure.category != FailureCategory::Cancellation {
                shared.failure_streak = shared.failure_streak.saturating_add(1);
            }
            shared.outcome.last_failure = Some(failure);
            shared.state = if shared.outcome.loaded.is_some() && !shared.catalog.is_empty() {
                ModelCacheState::Ready
            } else {
                ModelCacheState::Failed
            };
        }
    }
    if cooperative {
        shared.completion_pending = true;
    }
    settled.notify_all();
}

fn model_menu_catalog_state(outcome: CacheOutcome) -> ModelMenuCatalogState {
    let access = match (outcome.last_failure, outcome.loaded) {
        (Some(failed), None) => failed.access,
        (Some(failed), Some(_)) if failed.anonymous_fallback_used => failed.access,
        (_, Some(loaded)) => loaded.access,
        (None, None) => return ModelMenuCatalogState::default(),
    };
    let failure = outcome
        .last_failure
        .map(|failed| failed.failure)
        .or_else(|| outcome.loaded.and_then(|loaded| loaded.fallback_failure));
    ModelMenuCatalogState {
        access_level: Some(access.level),
        source: access.source,
        public_only_reason: access.public_only_reason,
        private_models_hidden: access.private_models_may_be_hidden,
        failure: failure.map(|failure| ModelMenuFailure {
            category: failure.category,
            retryable: failure.retryable,
        }),
    }
}

fn hydrate_menu_snapshot(menu: &mut ModelMenu, catalog: &[CatalogEntry], fallback: FallbackCapabilities) {
    menu.clear_snapshot();
    menu.items = catalog
        .iter()
        .map(|entry| ModelMenuItem {
            id: entry.id.clone(),
            capabilities: fallback(entry.id.as_str()).merge(Some(&entry.gateway_metadata())),
        })
        .collect();
    menu.load_state = ModelMenuLoadState::Ready;
}

fn model_provider(model: &str) -> &str {
    model.split_once('/').map_or("", |(provider, _)| provider)
}

fn find_catalog_model<'a>(catalog: &'a [CatalogEntry], model: &ModelId) -> Option<&'a CatalogEntry> {
    catalog.iter().find(|entry| &entry.id == model)
}

fn resolve_from_catalog(catalog: &[CatalogEntry], model: &ModelId, fallback: FallbackCapabilities) -> Capabilities {
    match find_catalog_model(catalog, model) {
        Some(entry) => fallback(model.as_str()).merge(Some(&entry.gateway_metadata())),
        None => fallback(model.as_str()),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod effort_menu_tests;
