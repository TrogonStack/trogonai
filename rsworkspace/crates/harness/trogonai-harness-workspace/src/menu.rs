//! Choosing among the session's directories.
//!
//! Only saved directories can be withdrawn, so a launch-time directory is a row
//! that shows and cannot be chosen. Keeping the rows and the actions as two
//! counts is what lets the list stay honest about what the session reaches while
//! offering only what is actually withdrawable.

use std::path::Path;

use trogonai_harness_types::MenuStep;

use crate::access::AdditionalDirectory;

/// What choosing the selected row asks for.
///
/// Naming the directory instead leaves nothing to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction<'a> {
    /// Add a directory to the session.
    Add,
    /// Withdraw this saved directory.
    Remove(&'a Path),
    /// Withdraw every saved directory.
    Clear,
}

/// Where the directory menu's selection is, when it is open at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMenu {
    selected: Option<usize>,
}

impl DirectoryMenu {
    /// A closed menu.
    #[must_use]
    pub const fn closed() -> Self {
        Self { selected: None }
    }

    /// Opens the menu at its first row, wherever it was before.
    pub const fn open(&mut self) {
        self.selected = Some(0);
    }

    /// Closes the menu and forgets the selection.
    pub const fn close(&mut self) {
        self.selected = None;
    }

    /// Whether the menu is showing.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.selected.is_some()
    }

    /// How many rows can be chosen: adding, one per saved directory, and
    /// clearing them all when there is more than nothing to clear.
    #[must_use]
    pub fn action_count(entries: &[AdditionalDirectory]) -> usize {
        let saved = saved_count(entries);
        1 + saved + usize::from(saved > 0)
    }

    /// How many rows are drawn, which counts the directories that show and
    /// cannot be withdrawn as well.
    #[must_use]
    pub fn row_count(entries: &[AdditionalDirectory]) -> usize {
        1 + entries.len() + usize::from(saved_count(entries) > 0)
    }

    /// Moves the selection one row, wrapping at either end.
    ///
    /// Answers whether anything moved, which is what tells a caller whether to
    /// redraw. A closed menu has nothing to move.
    pub fn step(&mut self, step: MenuStep, entries: &[AdditionalDirectory]) -> bool {
        let Some(selected) = self.selected else {
            return false;
        };
        let Some(next) = step.wrapping_from(selected, Self::action_count(entries)) else {
            return false;
        };
        self.selected = Some(next);
        true
    }

    /// What the selected row asks for.
    ///
    /// The selection is taken modulo the actions available, so a list that grew
    /// or shrank under an open menu still answers, rather than the caller having
    /// to reconcile the two.
    #[must_use]
    pub fn selected_action<'a>(&self, entries: &'a [AdditionalDirectory]) -> Option<MenuAction<'a>> {
        let chosen = self.selected? % Self::action_count(entries);
        if chosen == 0 {
            return Some(MenuAction::Add);
        }
        Some(match nth_saved(entries, chosen) {
            Some(entry) => MenuAction::Remove(entry.path()),
            None => MenuAction::Clear,
        })
    }

    /// Which drawn row the selection sits on.
    ///
    /// This is not the same number the action is derived from: the rows include
    /// the directories that cannot be withdrawn, and the actions do not.
    #[must_use]
    pub fn selected_row(&self, entries: &[AdditionalDirectory]) -> Option<usize> {
        let chosen = self.selected? % Self::action_count(entries);
        if chosen == 0 {
            return Some(0);
        }
        Some(match position_of_nth_saved(entries, chosen) {
            Some(index) => index + 1,
            None => entries.len() + 1,
        })
    }
}

/// How many of the directories were asked for by saved configuration.
fn saved_count(entries: &[AdditionalDirectory]) -> usize {
    entries.iter().filter(|entry| entry.is_saved()).count()
}

/// The saved directory the nth withdrawal row stands for, counting from one.
fn nth_saved(entries: &[AdditionalDirectory], nth: usize) -> Option<&AdditionalDirectory> {
    entries.iter().filter(|entry| entry.is_saved()).nth(nth.checked_sub(1)?)
}

/// Where that directory sits among all of them, withdrawable or not.
fn position_of_nth_saved(entries: &[AdditionalDirectory], nth: usize) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.is_saved())
        .map(|(index, _)| index)
        .nth(nth.checked_sub(1)?)
}

#[cfg(test)]
mod tests;
