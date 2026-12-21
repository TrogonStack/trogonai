//! Where a person is inside the settings surface.
//!
//! A closed menu holds no selection at all, which is what [`Option`] is for. The
//! reference stores a bool beside an index and every reader has to remember to
//! check the bool first; the one that forgets is `StatuslineMenu`, which is
//! saved only because the accessor it calls checks it for it.
//!
//! [`Option`]: core::option::Option

use trogonai_harness_types::{MenuStep, Window};

use crate::catalog::{Category, Change, Item, SettingId, Snapshot, cycled, filtered_count, item_at};

mod constants;
pub use constants::STATUSLINE_CHOICES;

/// One row in a menu that offers a fixed set of choices.
pub trait Choice: Copy {
    /// The setting this row changes.
    fn setting(&self) -> SettingId;

    /// What picking this row changes that setting to.
    fn change(&self, snapshot: &Snapshot) -> Change;
}

/// A selection into a fixed table of choices, open or closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChoiceMenu<C: Choice + 'static> {
    choices: &'static [C],
    selected: Option<usize>,
}

impl<C: Choice + 'static> ChoiceMenu<C> {
    /// A closed menu over `choices`.
    #[must_use]
    pub const fn new(choices: &'static [C]) -> Self {
        Self {
            choices,
            selected: None,
        }
    }

    /// Opens the menu on its first row.
    pub const fn open(&mut self) {
        self.selected = Some(0);
    }

    /// Opens the menu on the row at `index`, wrapping a row past the end.
    pub fn select(&mut self, index: usize) {
        self.selected = match self.choices.len() {
            0 => None,
            len => Some(index % len),
        };
    }

    /// Closes the menu, forgetting where the selection was.
    pub const fn close(&mut self) {
        self.selected = None;
    }

    /// Whether the menu is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.selected.is_some()
    }

    /// Every row, in the order they are listed.
    #[must_use]
    pub const fn choices(&self) -> &'static [C] {
        self.choices
    }

    /// Which row is selected, if the menu is open.
    #[must_use]
    pub const fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    /// Moves the selection one row, wrapping at either end.
    ///
    /// False when there was nothing to move: the menu is closed, or it has no
    /// rows to move between.
    pub fn move_selection(&mut self, step: MenuStep) -> bool {
        let Some(selected) = self.selected else {
            return false;
        };
        let Some(next) = step.wrapping_from(selected, self.choices.len()) else {
            return false;
        };
        self.selected = Some(next);
        true
    }

    /// The selected row.
    #[must_use]
    pub fn selected_choice(&self) -> Option<&'static C> {
        self.choices.get(self.selected?)
    }

    /// What picking the selected row would change.
    #[must_use]
    pub fn selected_change(&self, snapshot: &Snapshot) -> Option<Change> {
        Some(self.selected_choice()?.change(snapshot))
    }

    /// What stepping the selected row's setting to its next value would change.
    ///
    /// This is the other axis of the same menu: `move_selection` picks which
    /// setting is in hand, and this changes the setting in hand without leaving
    /// the row.
    #[must_use]
    pub fn cycle_selected(&self, snapshot: &Snapshot, step: MenuStep) -> Option<Change> {
        cycled(snapshot, self.selected_choice()?.setting(), step)
    }
}

/// One status-line part a person can show or hide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatuslineChoice {
    /// Its name.
    pub label: &'static str,
    /// One line on what it shows.
    pub description: &'static str,
    /// The setting that shows or hides it.
    pub setting: SettingId,
}

impl StatuslineChoice {
    /// Whether this part is shown now.
    #[must_use]
    pub fn is_enabled(&self, snapshot: &Snapshot) -> bool {
        snapshot.value(self.setting) == "on"
    }
}

impl Choice for StatuslineChoice {
    fn setting(&self) -> SettingId {
        self.setting
    }

    fn change(&self, snapshot: &Snapshot) -> Change {
        let shown = !self.is_enabled(snapshot);
        match self.setting {
            SettingId::StatuslineContext => Change::StatuslineContext(shown),
            SettingId::StatuslineSession => Change::StatuslineSession(shown),
            SettingId::StatuslinePlan => Change::StatuslinePlan(shown),
            _ => Change::StatuslineWorkspace(shown),
        }
    }
}

/// The status-line menu.
pub type StatuslineMenu = ChoiceMenu<StatuslineChoice>;

/// A closed status-line menu.
#[must_use]
pub const fn statusline_menu() -> StatuslineMenu {
    ChoiceMenu::new(&STATUSLINE_CHOICES)
}

/// Where a person is inside the full settings list.
///
/// Unlike the three fixed menus, what this one lists depends on the category and
/// the search, so the selection is an index into a filtered view that can change
/// under it. Every reader passes the snapshot and the query back in for exactly
/// that reason.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Menu {
    open: bool,
    category: Category,
    selected: usize,
    window_start: usize,
    startup_scrollback: bool,
}

impl Menu {
    /// Opens the menu on the first setting of every category.
    pub fn open(&mut self, startup_scrollback: bool) {
        *self = Self {
            open: true,
            startup_scrollback,
            ..Self::default()
        };
    }

    /// Closes the menu, forgetting where the selection was.
    pub fn close(&mut self) {
        *self = Self::default();
    }

    /// Whether the menu is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Which category is being listed.
    #[must_use]
    pub const fn category(&self) -> Category {
        self.category
    }

    /// Which row of the filtered list is selected.
    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected
    }

    /// The row the on-screen rows begin at.
    #[must_use]
    pub const fn window_start(&self) -> usize {
        self.window_start
    }

    /// Which rows of the filtered list are on screen, given the room to draw in.
    ///
    /// Derived rather than stored, because the row count depends on the search
    /// and the room depends on the terminal, and a window built from a
    /// remembered start plus either of those going stale is a window that draws
    /// rows the list does not have.
    #[must_use]
    pub fn window(&self, snapshot: &Snapshot, query: &str, visible_rows: u16) -> Window {
        let count = filtered_count(snapshot, self.category, query);
        Window::from_start(count, self.window_start, visible_rows.max(1))
    }

    /// Whether terminal output was being restored when the menu opened.
    #[must_use]
    pub const fn startup_scrollback(&self) -> bool {
        self.startup_scrollback
    }

    /// Puts the selection back at the top, for when the search changed.
    pub const fn reset_for_query(&mut self) {
        self.selected = 0;
        self.window_start = 0;
    }

    /// Lists the next category, wrapping at either end.
    pub fn cycle_category(&mut self, step: MenuStep) -> bool {
        if !self.open {
            return false;
        }
        self.category = self.category.stepped(step);
        self.reset_for_query();
        true
    }

    /// Moves the selection one row, wrapping at either end.
    ///
    /// False when there was nothing to move: the menu is closed, or the search
    /// turned nothing up.
    pub fn move_selection(&mut self, snapshot: &Snapshot, query: &str, step: MenuStep, visible_rows: u16) -> bool {
        if !self.open {
            return false;
        }
        let count = filtered_count(snapshot, self.category, query);
        let Some(next) = step.wrapping_from(self.selected, count) else {
            return false;
        };
        self.selected = next;
        self.window_start = Window::scrolled_to(self.window_start, count, next, visible_rows.max(1)).start();
        true
    }

    /// The setting the selection is on.
    #[must_use]
    pub fn selected_item<'a>(&self, snapshot: &'a Snapshot, query: &'a str) -> Option<Item<'a>> {
        if !self.open {
            return None;
        }
        let count = filtered_count(snapshot, self.category, query);
        if count == 0 {
            return None;
        }
        item_at(snapshot, self.category, query, self.selected % count)
    }

    /// What stepping the selected setting to its next value would change.
    #[must_use]
    pub fn cycle_selected(&self, snapshot: &Snapshot, query: &str, step: MenuStep) -> Option<Change> {
        cycled(snapshot, self.selected_item(snapshot, query)?.id, step)
    }
}

#[cfg(test)]
mod tests;
