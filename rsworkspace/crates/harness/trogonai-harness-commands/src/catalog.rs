//! Browsing the slash commands, and remembering where the browse got to.

use trogonai_harness_text::menu_query::{Field, Query, Tier, filter_floor};
use trogonai_harness_types::{MenuStep, Window};

use crate::spec::{SlashPresentationCategory, SlashRegistry, SlashSpec};

/// Where a `/help` browse has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HelpMenu {
    active: bool,
    category: Option<SlashPresentationCategory>,
    selected_index: usize,
    window_start: usize,
}

impl HelpMenu {
    /// Starts a browse at the first row.
    pub fn open(&mut self) {
        *self = Self {
            active: true,
            ..Self::default()
        };
    }

    /// Ends the browse, forgetting where it was.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Returns to the first row, which is what a changed query shows.
    pub fn reset_for_query(&mut self) {
        self.selected_index = 0;
        self.window_start = 0;
    }

    /// Whether a browse is under way.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// The row the browse is on, which may be past the end of a narrowed list.
    ///
    /// Every reader takes this modulo the current row count, because narrowing
    /// the list does not move the selection.
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected_index
    }

    /// The first row on screen.
    #[must_use]
    pub const fn window_start(&self) -> usize {
        self.window_start
    }

    /// The heading the browse is narrowed to, if any.
    #[must_use]
    pub const fn category(&self) -> Option<SlashPresentationCategory> {
        self.category
    }

    /// Walks one heading, wrapping through every heading and back to all of them.
    pub fn cycle_category(&mut self, delta: i32) -> bool {
        if !self.active || delta == 0 {
            return false;
        }
        let slot_count = SlashPresentationCategory::ALL.len() + 1;
        let slot_count = i32::try_from(slot_count).expect("category slots fit in i32");
        let current = self
            .category
            .and_then(|category| {
                SlashPresentationCategory::ALL
                    .iter()
                    .position(|candidate| *candidate == category)
            })
            .map_or(0, |index| index + 1);
        let mut next = current as i32 + delta;
        while next < 0 {
            next += slot_count;
        }
        while next >= slot_count {
            next -= slot_count;
        }
        self.category = if next == 0 {
            None
        } else {
            Some(SlashPresentationCategory::ALL[(next - 1) as usize])
        };
        self.reset_for_query();
        true
    }

    /// Walks one row, and scrolls only as far as it has to.
    ///
    /// Answers whether anything moved: a closed menu and an empty catalog both
    /// leave the keystroke for somebody else to route.
    pub fn step(&mut self, registry: SlashRegistry<'_>, query: &str, step: MenuStep, visible_items: u16) -> bool {
        let item_count = help_catalog_count_for_category(registry, self.category, query);
        if !self.active || item_count == 0 {
            return false;
        }
        let Some(selected) = step.wrapping_from(self.selected_index, item_count) else {
            return false;
        };
        self.selected_index = selected;
        self.window_start =
            Window::scrolled_to(self.window_start, item_count, self.selected_index, visible_items.max(1)).start();
        true
    }

    /// The command the browse is on.
    #[must_use]
    pub fn selected_spec<'specs>(&self, registry: SlashRegistry<'specs>, query: &str) -> Option<&'specs SlashSpec> {
        let item_count = help_catalog_count_for_category(registry, self.category, query);
        if !self.active || item_count == 0 {
            return None;
        }
        help_catalog_spec_at_for_category(registry, self.category, query, self.selected_index % item_count)
    }
}

/// How many commands a query leaves in the catalog.
#[must_use]
pub fn help_catalog_count(registry: SlashRegistry<'_>, query: &str) -> usize {
    matching_specs(registry, None, query).count()
}

/// How many commands a query leaves for one browse filter.
///
/// `None` counts every heading; a category counts only that heading.
#[must_use]
pub fn help_catalog_count_for_category(
    registry: SlashRegistry<'_>,
    category: Option<SlashPresentationCategory>,
    query: &str,
) -> usize {
    match category {
        Some(value) => matching_specs(registry, Some(value), query).count(),
        None => help_catalog_count(registry, query),
    }
}

/// How many commands a query leaves under one heading.
#[must_use]
pub fn help_catalog_category_count(
    registry: SlashRegistry<'_>,
    query: &str,
    category: SlashPresentationCategory,
) -> usize {
    matching_specs(registry, None, query)
        .filter(|spec| in_category(spec, category))
        .count()
}

/// The command at one row of the catalog, counting headings in order.
#[must_use]
pub fn help_catalog_spec_at<'specs>(
    registry: SlashRegistry<'specs>,
    query: &str,
    display_index: usize,
) -> Option<&'specs SlashSpec> {
    SlashPresentationCategory::ALL
        .iter()
        .flat_map(|category| matching_specs(registry, None, query).filter(move |spec| in_category(spec, *category)))
        .nth(display_index)
}

/// The command at one row of a filtered catalog.
#[must_use]
pub fn help_catalog_spec_at_for_category<'specs>(
    registry: SlashRegistry<'specs>,
    category: Option<SlashPresentationCategory>,
    query: &str,
    display_index: usize,
) -> Option<&'specs SlashSpec> {
    match category {
        None => help_catalog_spec_at(registry, query, display_index),
        Some(value) => matching_specs(registry, Some(value), query).nth(display_index),
    }
}

/// Whether a command is filed under one heading.
fn in_category(spec: &SlashSpec, category: SlashPresentationCategory) -> bool {
    spec.catalog.is_some_and(|catalog| catalog.category == category)
}

fn match_query(spec: &SlashSpec, query: &Query<'_>) -> Option<(Tier, usize)> {
    let catalog = spec.catalog?;
    let mut fields = vec![
        Field::name(spec.command),
        Field::text(catalog.help_entry),
        Field::text(catalog.completion_description),
        Field::text(catalog.category.label()),
    ];
    if spec.show_aliases_in_completion {
        fields.extend(spec.aliases.iter().map(|alias| Field::name(alias)));
    }
    query.rank(&fields)
}

fn matching_specs<'a>(
    registry: SlashRegistry<'a>,
    category: Option<SlashPresentationCategory>,
    query: &str,
) -> impl Iterator<Item = &'a SlashSpec> {
    let query = Query::new(query);
    let eligible =
        move |spec: &&SlashSpec| spec.catalog.is_some() && category.is_none_or(|category| in_category(spec, category));
    let floor = filter_floor(
        registry
            .commands()
            .iter()
            .filter(eligible)
            .map(|spec| match_query(spec, &query)),
    );
    registry
        .commands()
        .iter()
        .filter(eligible)
        .filter(move |spec| match_query(spec, &query).is_some_and(|(tier, _)| tier >= floor))
}

#[cfg(test)]
mod tests;
