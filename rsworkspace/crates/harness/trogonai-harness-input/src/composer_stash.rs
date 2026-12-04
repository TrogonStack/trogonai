//! Composer state set aside while the model catalog borrows the field.

use trogonai_harness_text::Composer;

use crate::editor::Editor;
use crate::entities::RegisteredEntities;
use crate::history::EditHistory;
use crate::prompt_history::{NavigationSnapshot, PromptHistory};
use crate::vertical::VerticalNavigation;

/// Composer state moved out of the live field for a catalog flow.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ComposerStash {
    composer: Composer,
    entities: RegisteredEntities,
    history: EditHistory,
    vertical: VerticalNavigation,
    history_nav: NavigationSnapshot,
}

/// The live composer pieces a stash moves in and out of.
///
/// Callers retain ownership of every referenced value.
pub struct ComposerView<'composer> {
    /// The composer and everything written against its text.
    pub editor: &'composer mut Editor,
    /// The prompts already sent, including any walk through them.
    pub prompts: &'composer mut PromptHistory,
}

impl ComposerStash {
    /// Moves the live composer state into a stash, leaving an empty field.
    #[must_use]
    pub fn capture(view: ComposerView<'_>) -> Self {
        Self {
            composer: std::mem::take(view.editor.composer_mut()),
            entities: std::mem::take(&mut view.editor.entities),
            history: std::mem::replace(view.editor.history_mut(), EditHistory::new()),
            vertical: std::mem::take(&mut view.editor.vertical),
            history_nav: view.prompts.take_navigation(),
        }
    }

    /// Puts the stashed state back, dropping whatever the flow wrote.
    pub fn restore(self, view: ComposerView<'_>) {
        *view.editor.composer_mut() = self.composer;
        view.editor.entities = self.entities;
        *view.editor.history_mut() = self.history;
        view.editor.vertical = self.vertical;
        view.prompts.restore_navigation(self.history_nav);
    }
}

#[cfg(test)]
mod tests;
