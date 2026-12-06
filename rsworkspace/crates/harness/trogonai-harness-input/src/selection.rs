//! Dragging a selection across the composer text.

use crate::editor::Editor;

impl Editor {
    /// Drops a selection anchor at `at`, and answers whether anything moved.
    pub fn begin_selection(&mut self, at: usize) -> bool {
        let changed = self.composer.begin_selection(at);
        self.vertical.reset();
        changed
    }

    /// Drags the selection out to `at`, and answers whether anything moved.
    ///
    /// A drag that lands where the cursor already is gives up nothing, the
    /// aimed-at column included: the person has not actually moved yet.
    pub fn extend_selection(&mut self, at: usize) -> bool {
        if !self.composer.extend_selection(at) {
            return false;
        }
        self.vertical.reset();
        true
    }

    /// Ends a drag, forgetting an anchor that never left the cursor.
    pub fn finish_selection(&mut self) {
        self.composer.finish_selection();
    }

    /// The selected text, if any is.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        self.composer.selected_text()
    }

    /// Selects everything, and answers whether there was anything to select.
    pub fn select_all(&mut self) -> bool {
        self.vertical.reset();
        self.composer.select_all()
    }
}

#[cfg(test)]
mod tests;
