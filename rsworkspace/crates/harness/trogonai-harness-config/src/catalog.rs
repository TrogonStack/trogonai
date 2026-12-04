//! Every setting a person can see and change, and what each one is set to.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_text::menu_query::{Field, Query, Tier, filter_floor};
use trogonai_harness_types::{MenuStep, ModelId, ReasoningEffort};

use crate::sound::SoundLevel;

mod constants;
use constants::SPECS;

/// The group a setting is listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Category {
    /// Every setting, whatever its group.
    #[default]
    All,
    /// What the session looks like.
    Interface,
    /// How the agent runs.
    Agent,
    /// What the session tells the person about.
    Notifications,
    /// Everything that needs a reason to touch.
    Advanced,
}

impl Category {
    /// Every category, in the order they are offered.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Interface,
        Self::Agent,
        Self::Notifications,
        Self::Advanced,
    ];

    /// How this category is named to a person.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Interface => "Interface",
            Self::Agent => "Agent",
            Self::Notifications => "Notifications",
            Self::Advanced => "Advanced",
        }
    }

    /// The next category, wrapping at either end.
    #[must_use]
    pub fn stepped(self, step: MenuStep) -> Self {
        let index = Self::ALL.iter().position(|it| *it == self).unwrap_or(0);
        let next = step.wrapping_from(index, Self::ALL.len()).unwrap_or_default();
        Self::ALL[next]
    }
}

/// A setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingId {
    /// Whether the status line shows context usage.
    StatuslineContext,
    /// Whether the status line shows the session title.
    StatuslineSession,
    /// Whether the status line shows the workspace and its branch.
    StatuslineWorkspace,
    /// Whether the status line shows the provider plan's fullest window.
    StatuslinePlan,
    /// Whether slash-command results are grouped.
    SlashMenuCategories,
    /// Whether a group of tool calls is shown as one summary.
    CollapseToolCalls,
    /// Whether the runtime names a session from its first prompt.
    SessionTitles,
    /// The model new turns run on.
    Model,
    /// How hard that model thinks.
    Effort,
    /// Whether to ask the model for faster inference.
    FastMode,
    /// When the session asks before acting.
    PermissionMode,
    /// How loud the session is.
    SoundLevel,
    /// Whether terminal output is restored at startup.
    StartupScrollback,
    /// Whether accepted prompts are kept for history.
    PromptHistory,
}

impl SettingId {
    /// Every setting, in the order they are listed.
    pub const ALL: [Self; 14] = [
        Self::StatuslineContext,
        Self::StatuslineSession,
        Self::StatuslineWorkspace,
        Self::StatuslinePlan,
        Self::SlashMenuCategories,
        Self::CollapseToolCalls,
        Self::SessionTitles,
        Self::Model,
        Self::Effort,
        Self::FastMode,
        Self::PermissionMode,
        Self::SoundLevel,
        Self::StartupScrollback,
        Self::PromptHistory,
    ];

    /// The key this setting is written under, which a search also matches on.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::StatuslineContext => "statusline_context",
            Self::StatuslineSession => "statusline_session",
            Self::StatuslineWorkspace => "statusline_workspace",
            Self::StatuslinePlan => "statusline_plan",
            Self::SlashMenuCategories => "slash_menu_categories",
            Self::CollapseToolCalls => "collapse_tool_calls",
            Self::SessionTitles => "session_titles",
            Self::Model => "model",
            Self::Effort => "effort",
            Self::FastMode => "fast_mode",
            Self::PermissionMode => "permission_mode",
            Self::SoundLevel => "sound_level",
            Self::StartupScrollback => "startup_scrollback",
            Self::PromptHistory => "prompt_history",
        }
    }

    /// What this setting is called and where it is listed.
    #[must_use]
    pub fn spec(self) -> &'static Spec {
        &SPECS[self as usize]
    }
}

/// What a setting is called, where it is listed, and what it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// Which setting.
    pub id: SettingId,
    /// The group it is listed under.
    pub category: Category,
    /// Its name.
    pub label: &'static str,
    /// One line on what it does.
    pub description: &'static str,
}

/// What every setting is currently set to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The model new turns run on, if one is chosen.
    pub model: Option<ModelId>,
    /// How hard that model is asked to think.
    pub effort: ReasoningEffort,
    /// The effort levels this model offers, in the order it listed them.
    pub reasoning_efforts: Vec<ReasoningEffort>,
    /// Whether faster inference is asked for.
    pub fast_mode: bool,
    /// Whether this model can be asked for it at all.
    pub supports_fast_mode: bool,
    /// When the session asks before acting.
    pub permission_mode: PermissionMode,
    /// Whether the status line shows context usage.
    pub statusline_context: bool,
    /// Whether the status line shows the session title.
    pub statusline_session: bool,
    /// Whether the status line shows the workspace and its branch.
    pub statusline_workspace: bool,
    /// Whether the status line shows the provider plan's fullest window.
    pub statusline_plan: bool,
    /// Whether slash-command results are grouped.
    pub slash_menu_categories: bool,
    /// Whether a group of tool calls is shown as one summary.
    pub collapse_tool_calls: bool,
    /// Whether the runtime names a session from its first prompt.
    pub session_titles: bool,
    /// Whether terminal output is restored at startup.
    pub startup_scrollback: bool,
    /// Whether accepted prompts are kept for history.
    pub prompt_history: bool,
    /// How loud the session is.
    pub sound_level: SoundLevel,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            model: None,
            effort: ReasoningEffort::Auto,
            reasoning_efforts: Vec::new(),
            fast_mode: false,
            supports_fast_mode: false,
            permission_mode: PermissionMode::Ask,
            statusline_context: false,
            statusline_session: false,
            statusline_workspace: false,
            statusline_plan: false,
            slash_menu_categories: true,
            collapse_tool_calls: false,
            session_titles: true,
            startup_scrollback: true,
            prompt_history: true,
            sound_level: SoundLevel::On,
        }
    }
}

impl Snapshot {
    /// What `id` is set to, spelled the way it is written and shown.
    ///
    /// A model nobody has chosen reads as nothing at all, which is what the
    /// settings surface shows for it.
    #[must_use]
    pub fn value(&self, id: SettingId) -> &str {
        match id {
            SettingId::Model => self.model.as_ref().map_or("", ModelId::as_str),
            SettingId::Effort => self.effort.display_label(),
            SettingId::FastMode => on_off(self.fast_mode),
            SettingId::PermissionMode => self.permission_mode.label(),
            SettingId::StatuslineContext => on_off(self.statusline_context),
            SettingId::StatuslineSession => on_off(self.statusline_session),
            SettingId::StatuslineWorkspace => on_off(self.statusline_workspace),
            SettingId::StatuslinePlan => on_off(self.statusline_plan),
            SettingId::SlashMenuCategories => on_off(self.slash_menu_categories),
            SettingId::CollapseToolCalls => on_off(self.collapse_tool_calls),
            SettingId::SessionTitles => on_off(self.session_titles),
            SettingId::StartupScrollback => on_off(self.startup_scrollback),
            SettingId::PromptHistory => on_off(self.prompt_history),
            SettingId::SoundLevel => self.sound_level.label(),
        }
    }
}

/// One setting, as a row in the settings surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item<'a> {
    /// Which setting.
    pub id: SettingId,
    /// The group it is listed under.
    pub category: Category,
    /// Its name.
    pub label: &'static str,
    /// One line on what it does.
    pub description: &'static str,
    /// What it is set to now.
    pub value: &'a str,
}

/// A setting, changed to a value that setting can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Whether the status line shows context usage.
    StatuslineContext(bool),
    /// Whether the status line shows the session title.
    StatuslineSession(bool),
    /// Whether the status line shows the workspace and its branch.
    StatuslineWorkspace(bool),
    /// Whether the status line shows the provider plan's fullest window.
    StatuslinePlan(bool),
    /// Whether slash-command results are grouped.
    SlashMenuCategories(bool),
    /// Whether a group of tool calls is shown as one summary.
    CollapseToolCalls(bool),
    /// Whether the runtime names a session from its first prompt.
    SessionTitles(bool),
    /// The model new turns run on.
    Model(ModelId),
    /// How hard that model thinks.
    Effort(ReasoningEffort),
    /// Whether to ask the model for faster inference.
    FastMode(bool),
    /// When the session asks before acting.
    PermissionMode(PermissionMode),
    /// How loud the session is.
    SoundLevel(SoundLevel),
    /// Whether terminal output is restored at startup.
    StartupScrollback(bool),
    /// Whether accepted prompts are kept for history.
    PromptHistory(bool),
}

impl Change {
    /// Which setting this changes.
    #[must_use]
    pub const fn setting(&self) -> SettingId {
        match self {
            Self::StatuslineContext(_) => SettingId::StatuslineContext,
            Self::StatuslineSession(_) => SettingId::StatuslineSession,
            Self::StatuslineWorkspace(_) => SettingId::StatuslineWorkspace,
            Self::StatuslinePlan(_) => SettingId::StatuslinePlan,
            Self::SlashMenuCategories(_) => SettingId::SlashMenuCategories,
            Self::CollapseToolCalls(_) => SettingId::CollapseToolCalls,
            Self::SessionTitles(_) => SettingId::SessionTitles,
            Self::Model(_) => SettingId::Model,
            Self::Effort(_) => SettingId::Effort,
            Self::FastMode(_) => SettingId::FastMode,
            Self::PermissionMode(_) => SettingId::PermissionMode,
            Self::SoundLevel(_) => SettingId::SoundLevel,
            Self::StartupScrollback(_) => SettingId::StartupScrollback,
            Self::PromptHistory(_) => SettingId::PromptHistory,
        }
    }

    /// The value this change sets, spelled the way it is written and shown.
    #[must_use]
    pub fn value(&self) -> &str {
        match self {
            Self::StatuslineContext(on)
            | Self::StatuslineSession(on)
            | Self::StatuslineWorkspace(on)
            | Self::StatuslinePlan(on)
            | Self::SlashMenuCategories(on)
            | Self::CollapseToolCalls(on)
            | Self::SessionTitles(on)
            | Self::FastMode(on)
            | Self::StartupScrollback(on)
            | Self::PromptHistory(on) => on_off(*on),
            Self::Model(model) => model.as_str(),
            Self::Effort(effort) => effort.display_label(),
            Self::PermissionMode(mode) => mode.label(),
            Self::SoundLevel(level) => level.label(),
        }
    }
}

/// Every setting in `category` whose text a search for `query` matches.
///
/// A query is matched token by token, and every token has to match something
/// about the setting: its name, its description, what it is set to, or the key
/// it is stored under.
pub fn items<'a>(snapshot: &'a Snapshot, category: Category, query: &'a str) -> impl Iterator<Item = Item<'a>> + 'a {
    let prepared = Query::new(query);
    let floor = filter_floor(
        SPECS
            .iter()
            .filter(|spec| category == Category::All || spec.category == category)
            .map(|spec| match_query(snapshot, spec, &prepared)),
    );
    SPECS
        .iter()
        .filter(move |spec| {
            (category == Category::All || spec.category == category)
                && match_query(snapshot, spec, &prepared).is_some_and(|(tier, _)| tier >= floor)
        })
        .map(move |spec| Item {
            id: spec.id,
            category: spec.category,
            label: spec.label,
            description: spec.description,
            value: snapshot.value(spec.id),
        })
}

/// How many settings a search in `category` turns up.
#[must_use]
pub fn filtered_count(snapshot: &Snapshot, category: Category, query: &str) -> usize {
    items(snapshot, category, query).count()
}

/// The setting a search in `category` turns up at `index`.
#[must_use]
pub fn item_at<'a>(snapshot: &'a Snapshot, category: Category, query: &'a str, index: usize) -> Option<Item<'a>> {
    items(snapshot, category, query).nth(index)
}

/// Every value `id` can be cycled to, in the order they are offered.
///
/// Empty means there is nothing to cycle. The model has no list here because it
/// is chosen from a catalog rather than stepped through, and fast mode has none
/// unless the model supports it or is already using it.
#[must_use]
pub fn options(snapshot: &Snapshot, id: SettingId) -> Vec<Change> {
    match id {
        SettingId::Model => Vec::new(),
        SettingId::Effort => {
            if snapshot.reasoning_efforts.is_empty() && snapshot.effort.is_default() {
                return Vec::new();
            }
            std::iter::once(ReasoningEffort::Auto)
                .chain(snapshot.reasoning_efforts.iter().cloned())
                .map(Change::Effort)
                .collect()
        }
        SettingId::FastMode => {
            if snapshot.supports_fast_mode || snapshot.fast_mode {
                on_off_options(Change::FastMode)
            } else {
                Vec::new()
            }
        }
        SettingId::PermissionMode => vec![
            Change::PermissionMode(PermissionMode::Ask),
            Change::PermissionMode(PermissionMode::Auto),
            Change::PermissionMode(PermissionMode::Yolo),
        ],
        SettingId::SoundLevel => SoundLevel::CHOICES.into_iter().map(Change::SoundLevel).collect(),
        SettingId::StatuslineContext => on_off_options(Change::StatuslineContext),
        SettingId::StatuslineSession => on_off_options(Change::StatuslineSession),
        SettingId::StatuslineWorkspace => on_off_options(Change::StatuslineWorkspace),
        SettingId::StatuslinePlan => on_off_options(Change::StatuslinePlan),
        SettingId::SlashMenuCategories => on_off_options(Change::SlashMenuCategories),
        SettingId::CollapseToolCalls => on_off_options(Change::CollapseToolCalls),
        SettingId::SessionTitles => on_off_options(Change::SessionTitles),
        SettingId::StartupScrollback => on_off_options(Change::StartupScrollback),
        SettingId::PromptHistory => on_off_options(Change::PromptHistory),
    }
}

/// How many values `id` can be cycled to.
#[must_use]
pub fn option_count(snapshot: &Snapshot, id: SettingId) -> usize {
    options(snapshot, id).len()
}

/// The value `id` would be set to by picking `index` from its options.
#[must_use]
pub fn option_at(snapshot: &Snapshot, id: SettingId, index: usize) -> Option<Change> {
    options(snapshot, id).into_iter().nth(index)
}

/// Which of `id`'s options it is set to now.
///
/// Nothing, when a setting holds a value that is not offered as an option: a
/// sound level derived from notification settings that disagree, or an effort
/// level the model has stopped listing.
#[must_use]
pub fn selected_option_index(snapshot: &Snapshot, id: SettingId) -> Option<usize> {
    let current = snapshot.value(id);
    options(snapshot, id)
        .iter()
        .position(|option| option.value().eq_ignore_ascii_case(current))
}

/// The value one step past what `id` is set to now.
///
/// A setting holding a value that is not offered cycles from the first option,
/// so a step always lands somewhere a person can get back from.
#[must_use]
pub fn cycled(snapshot: &Snapshot, id: SettingId, step: MenuStep) -> Option<Change> {
    let options = options(snapshot, id);
    let current = selected_option_index(snapshot, id).unwrap_or(0);
    let next = step.wrapping_from(current, options.len())?;
    options.into_iter().nth(next)
}

fn on_off_options(change: fn(bool) -> Change) -> Vec<Change> {
    vec![change(false), change(true)]
}

fn match_query(snapshot: &Snapshot, spec: &Spec, query: &Query<'_>) -> Option<(Tier, usize)> {
    query.rank(&[
        Field::name(spec.label),
        Field::name(spec.id.key()),
        Field::text(spec.description),
        Field::text(snapshot.value(spec.id)),
    ])
}

const fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

#[cfg(test)]
mod tests;
