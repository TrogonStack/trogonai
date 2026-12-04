//! The skills picker: what it shows, in what order, and where the selection is.
//!
//! Order is match quality first and root second: a skill whose name starts with
//! what was typed outranks one that merely mentions it, and within one rank the
//! groups keep their usual order.

use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_text::menu_query::{Field, Query, Tier};
use trogonai_harness_types::list_window::{MenuStep, Window};
use trogonai_harness_types::span::Span;

use crate::contract::SkillSource;
use crate::skill::{Skill, SkillGroup};

mod constants;
pub use constants::{MAX_QUERY_BYTES, MAX_VISIBLE_ROWS};

/// Which roots the picker is currently showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SourceFilter {
    /// Every root.
    #[default]
    All,
    /// Managed installs.
    Trogonai,
    /// The workspace's own `skills/`.
    Workspace,
    /// Claude's layout, in the workspace or the home directory.
    Claude,
    /// Codex's layout, in the workspace or the home directory.
    Codex,
    /// The shared `.agents` layout, in the workspace or the home directory.
    Agents,
    /// OpenCode's layout, in the workspace or the home directory.
    Opencode,
    /// Claw's layout, in the workspace or the home directory.
    Claw,
}

impl SourceFilter {
    /// Every filter, in the order a keystroke cycles through them.
    ///
    /// Nothing depends on the declaration order, so this is the only order there is.
    pub const ALL: [Self; 8] = [
        Self::All,
        Self::Trogonai,
        Self::Workspace,
        Self::Claude,
        Self::Codex,
        Self::Agents,
        Self::Opencode,
        Self::Claw,
    ];

    /// The filter's name in the picker's header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Trogonai => "Trogonai",
            Self::Workspace => "Workspace",
            Self::Opencode => "OpenCode",
            Self::Codex => "Codex",
            Self::Claude => "Claude",
            Self::Agents => "Agents",
            Self::Claw => "Claw",
        }
    }

    /// The filter that narrows the picker to one root's layout.
    ///
    /// A workspace root and the matching global root answer with the same
    /// filter, because a user narrowing to Codex means the tool, not the
    /// directory it happened to be found in.
    #[must_use]
    pub const fn for_source(source: SkillSource) -> Self {
        match source {
            SkillSource::GlobalTrogonai | SkillSource::WorkspaceTrogonai => Self::Trogonai,
            SkillSource::WorkspaceShared => Self::Workspace,
            SkillSource::WorkspaceOpencode | SkillSource::GlobalOpencode => Self::Opencode,
            SkillSource::WorkspaceCodex | SkillSource::GlobalCodex => Self::Codex,
            SkillSource::WorkspaceClaude | SkillSource::GlobalClaude => Self::Claude,
            SkillSource::WorkspaceAgents | SkillSource::GlobalAgents => Self::Agents,
            SkillSource::WorkspaceClaw | SkillSource::GlobalClaw => Self::Claw,
        }
    }

    /// Whether the picker shows skills from this root.
    #[must_use]
    pub fn accepts(self, source: SkillSource) -> bool {
        self == Self::All || Self::for_source(source) == self
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|candidate| *candidate == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatchRank(trogonai_harness_text::menu_query::Tier, usize);

impl MatchRank {
    const ALL: [Self; 20] = ranks();

    fn of(skill: &Skill, query: &trogonai_harness_text::menu_query::Query<'_>) -> Option<Self> {
        let path = skill.path().to_string_lossy();
        query
            .rank(&[
                Field::name(skill.name().as_str()),
                Field::text(skill.description()),
                Field::text(skill.source().short_label()),
                Field::text(&path),
            ])
            .map(|(tier, field)| Self(tier, field))
    }
}

const fn ranks() -> [MatchRank; 20] {
    let tiers = [Tier::Exact, Tier::Prefix, Tier::Substring, Tier::Words, Tier::Fuzzy];
    let mut ranks = [MatchRank(Tier::Fuzzy, 0); 20];
    let mut index = 0;
    while index < 20 {
        ranks[index] = MatchRank(tiers[index / 4], index % 4);
        index += 1;
    }
    ranks
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    let prefix = prefix.as_bytes();
    let haystack = haystack.as_bytes();
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Whether a mention query can still own skill completion.
#[must_use]
pub fn mention_menu_open(skills: &[Skill], filter: SourceFilter, query: &str) -> bool {
    if query
        .bytes()
        .any(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'-' | b'_'))
    {
        let query = Query::new(query);
        return skills
            .iter()
            .filter(|skill| filter.accepts(skill.source()))
            .any(|skill| {
                query
                    .rank(&[Field::name(skill.name().as_str())])
                    .is_some_and(|(tier, _)| tier >= Tier::Substring)
            });
    }
    MenuView::new(skills, filter, query).count() > 0
}

/// A visible mention selection bound to the composer text that offered it.
#[derive(Clone, Debug)]
pub struct MentionCompletion {
    /// The current sigil and query range.
    pub target: Span,
    /// The exact query occupying the target after its sigil.
    pub query: String,
    /// The catalog skill that accepting this selection binds.
    pub skill: Skill,
    /// The disambiguating source shown by the picker.
    pub display_source: Option<crate::SkillSource>,
}

/// One row of the picker: where it is drawn, and which skill it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MenuEntry {
    /// The row's position in the picker.
    pub display_index: usize,
    /// The skill's position in the catalog.
    pub actual_index: usize,
}

/// The catalog in display order, without a copy of it.
///
/// The iterator is the surface here, and the answers are what an iterator already does.
#[derive(Debug, Clone, Copy)]
pub struct MenuView<'s, 'q> {
    skills: &'s [Skill],
    filter: SourceFilter,
    query: &'q str,
    match_rank: usize,
    group: usize,
    next_actual_index: usize,
    next_display_index: usize,
}

impl<'s, 'q> MenuView<'s, 'q> {
    /// The rows a picker with this filter and this query shows.
    #[must_use]
    pub const fn new(skills: &'s [Skill], filter: SourceFilter, query: &'q str) -> Self {
        Self {
            skills,
            filter,
            query,
            match_rank: 0,
            group: 0,
            next_actual_index: 0,
            next_display_index: 0,
        }
    }

    /// The catalog index the picker draws at `display_index`.
    #[must_use]
    pub fn actual_index_at(mut self, display_index: usize) -> Option<usize> {
        self.find(|entry| entry.display_index == display_index)
            .map(|entry| entry.actual_index)
    }

    /// Where the picker draws the skill at `actual_index`, and `None` when the
    /// filter or the query hides it.
    #[must_use]
    pub fn display_index_of(mut self, actual_index: usize) -> Option<usize> {
        self.find(|entry| entry.actual_index == actual_index)
            .map(|entry| entry.display_index)
    }

    /// The skill the picker draws at `display_index`.
    #[must_use]
    pub fn skill_at(self, display_index: usize) -> Option<&'s Skill> {
        let skills = self.skills;
        self.actual_index_at(display_index)
            .map(|actual_index| &skills[actual_index])
    }

    /// The skills from `first_display_index` on, in display order.
    pub fn skills_from(self, first_display_index: usize) -> impl Iterator<Item = &'s Skill> {
        let skills = self.skills;
        self.skip(first_display_index)
            .map(move |entry| &skills[entry.actual_index])
    }
}

impl Iterator for MenuView<'_, '_> {
    type Item = MenuEntry;

    fn next(&mut self) -> Option<Self::Item> {
        let query = trogonai_harness_text::menu_query::Query::new(self.query);
        while self.match_rank < MatchRank::ALL.len() {
            let match_rank = MatchRank::ALL[self.match_rank];
            let group = SkillGroup::ALL[self.group];
            while self.next_actual_index < self.skills.len() {
                let actual_index = self.next_actual_index;
                self.next_actual_index += 1;

                let skill = &self.skills[actual_index];
                if MatchRank::of(skill, &query) != Some(match_rank) {
                    continue;
                }
                if skill.source().group() != group {
                    continue;
                }
                if !self.filter.accepts(skill.source()) {
                    continue;
                }

                let display_index = self.next_display_index;
                self.next_display_index += 1;
                return Some(MenuEntry {
                    display_index,
                    actual_index,
                });
            }

            self.group += 1;
            if self.group == SkillGroup::ALL.len() {
                self.group = 0;
                self.match_rank += 1;
            }
            self.next_actual_index = 0;
        }
        None
    }
}

/// The rest of the one skill name a query is a prefix of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameCompletion<'a> {
    /// The skill the completion names.
    pub skill: &'a Skill,
    /// What the query is missing to spell the name in full.
    pub suffix: &'a str,
}

/// The first skill whose name continues the query.
///
/// A name equal to the query has nothing to complete, and a query that only
/// appears in a description completes nothing either: an inline completion that
/// rewrites what was typed into an unrelated name is worse than none.
///
/// The suffix starts where the query ends. Case-insensitive matching over ASCII
/// leaves the multi-byte structure of the name untouched, so that offset is a
/// character boundary whenever the prefix matched.
#[must_use]
pub fn first_name_completion<'a>(skills: &'a [Skill], query: &str) -> Option<NameCompletion<'a>> {
    if query.is_empty() {
        return None;
    }
    skills.iter().find_map(|skill| {
        let name = skill.name().as_str();
        if name.len() <= query.len() || !starts_with_ignore_ascii_case(name, query) {
            return None;
        }
        Some(NameCompletion {
            skill,
            suffix: name.get(query.len()..)?,
        })
    })
}

/// What the user typed to open the picker.
///
/// It decides what accepting a row does to the text: a command replaces the
/// line, a mention replaces the sigil and the word after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MenuOrigin {
    /// A slash command asked for the picker.
    #[default]
    Command,
    /// A `$` mention in the composer.
    Dollar,
    /// A `/` mention in the composer.
    Slash,
    /// A paste that looked like a skill reference.
    Paste,
}

impl MenuOrigin {
    /// Whether the picker was opened from a composer mention rather than a command.
    ///
    /// A mention picker hides itself when the query matches nothing, because an
    /// empty dropdown under a half-typed sigil is noise; a command picker stays
    /// open so the person can change the filter instead.
    #[must_use]
    pub const fn is_mention(self) -> bool {
        match self {
            Self::Dollar | Self::Paste => true,
            Self::Command | Self::Slash => false,
        }
    }
}

/// The skills picker.
///
/// The catalog is not a field: every method takes the slice it belongs to, so a
/// menu can never hold a stale copy of the list it is drawing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillMenu {
    active: bool,
    source_filter: SourceFilter,
    selected_index: usize,
    window: Window,
    origin: MenuOrigin,
    target: Option<Span>,
    query: String,
}

impl SkillMenu {
    /// A closed picker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the picker is on screen.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Which roots the picker is showing.
    #[must_use]
    pub const fn source_filter(&self) -> SourceFilter {
        self.source_filter
    }

    /// Which row is selected, as a display index.
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// The rows on screen.
    #[must_use]
    pub const fn window(&self) -> Window {
        self.window
    }

    /// What opened the picker.
    #[must_use]
    pub const fn origin(&self) -> MenuOrigin {
        self.origin
    }

    /// The composer text accepting a row replaces.
    #[must_use]
    pub const fn target(&self) -> Option<Span> {
        self.target
    }

    /// Retargets what accepting a row replaces.
    ///
    /// The text under a mention grows as it is typed, so the span the picker was
    /// opened on stops being the span it will replace.
    pub const fn set_target(&mut self, target: Option<Span>) {
        self.target = target;
    }

    /// What has been typed to narrow the picker.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Opens the picker on the whole catalog.
    pub fn open(&mut self, items: &[Skill]) {
        self.open_with_query(items, MenuOrigin::Command, None, "");
    }

    /// Opens the picker already narrowed by what the user typed.
    pub fn open_with_query(&mut self, items: &[Skill], origin: MenuOrigin, target: Option<Span>, query: &str) {
        self.active = true;
        self.source_filter = SourceFilter::All;
        self.origin = origin;
        self.target = target;
        self.set_query(query);
        self.clamp(items);
    }

    /// Opens the picker with one row already selected.
    pub fn open_focused(&mut self, items: &[Skill], filter: SourceFilter, display_index: usize) {
        self.active = true;
        self.source_filter = filter;
        self.origin = MenuOrigin::Command;
        self.target = None;
        self.set_query("");
        let item_count = self.filtered_item_count(items);
        self.selected_index = match item_count {
            0 => 0,
            count => display_index.min(count - 1),
        };
        self.window = Window::scrolled_to(self.window.start(), item_count, self.selected_index, MAX_VISIBLE_ROWS);
    }

    /// Opens the picker on the one skill with this name.
    ///
    /// Refuses a name two roots define: focusing one of them would be a guess at
    /// which the user meant, and the picker exists to let them say.
    pub fn open_focused_by_name(&mut self, items: &[Skill], name: &str) -> bool {
        let mut matched: Option<usize> = None;
        for (actual_index, skill) in items.iter().enumerate() {
            if skill.name().as_str() != name {
                continue;
            }
            if matched.is_some() {
                return false;
            }
            matched = Some(actual_index);
        }
        let Some(actual_index) = matched else {
            return false;
        };
        let filter = SourceFilter::for_source(items[actual_index].source());
        let Some(display_index) = MenuView::new(items, filter, "").display_index_of(actual_index) else {
            return false;
        };
        self.open_focused(items, filter, display_index);
        true
    }

    /// Closes the picker and forgets everything about it.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Narrows the picker to `query`.
    ///
    /// A query longer than [`MAX_QUERY_BYTES`] is cut on a character boundary.
    pub fn set_query(&mut self, query: &str) {
        self.query.clear();
        self.query.push_str(prefix_by_bytes(query, MAX_QUERY_BYTES));
    }

    /// Moves the selection by `delta` rows, assuming the picker's own height.
    pub fn move_selection(&mut self, items: &[Skill], delta: i32) -> bool {
        self.move_selection_visible_rows(items, delta, MAX_VISIBLE_ROWS)
    }

    /// Moves the selection by `delta` rows through a picker `visible_rows` tall.
    ///
    /// The ends clamp instead of wrapping: past the last skill the selection
    /// stays on it, which is what stops a held key from cycling.
    pub fn move_selection_visible_rows(&mut self, items: &[Skill], delta: i32, visible_rows: u16) -> bool {
        let item_count = self.filtered_item_count(items);
        if !self.active || item_count == 0 {
            return false;
        }
        let max_rows = visible_rows.max(1);
        let current = self.selected_index % item_count;
        self.selected_index = match usize::try_from(delta) {
            Ok(forward) => current.saturating_add(forward).min(item_count - 1),
            Err(_) => current.saturating_sub(delta.unsigned_abs() as usize),
        };
        self.window = Window::scrolled_to(self.window.start(), item_count, self.selected_index, max_rows);
        true
    }

    /// Cycles which roots the picker shows.
    pub fn move_source_filter(&mut self, items: &[Skill], step: MenuStep) -> bool {
        if !self.active {
            return false;
        }
        let Some(next) = step.wrapping_from(self.source_filter.index(), SourceFilter::ALL.len()) else {
            return false;
        };
        self.source_filter = SourceFilter::ALL[next];
        self.selected_index = 0;
        self.window = Window::default();
        self.clamp(items);
        true
    }

    /// Pulls the selection back inside a catalog that changed under it.
    pub fn clamp(&mut self, items: &[Skill]) {
        let item_count = self.filtered_item_count(items);
        if item_count == 0 {
            self.selected_index = 0;
            self.window = Window::default();
            return;
        }
        if self.selected_index >= item_count {
            self.selected_index = item_count - 1;
        }
        self.window = Window::scrolled_to(self.window.start(), item_count, self.selected_index, MAX_VISIBLE_ROWS);
    }

    /// How many rows the picker has to draw.
    #[must_use]
    pub fn filtered_item_count(&self, items: &[Skill]) -> usize {
        MenuView::new(items, self.source_filter, self.query()).count()
    }

    /// The skill the selected row draws.
    #[must_use]
    pub fn selected_skill<'a>(&self, items: &'a [Skill]) -> Option<&'a Skill> {
        if !self.active {
            return None;
        }
        let item_count = self.filtered_item_count(items);
        if item_count == 0 {
            return None;
        }
        MenuView::new(items, self.source_filter, self.query()).skill_at(self.selected_index % item_count)
    }
}

#[cfg(test)]
mod tests;
