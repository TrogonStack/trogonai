//! Turning the backslash somebody just typed into a new line.

use trogonai_harness_text::Composer;

use crate::editor::Editor;
use crate::history::{CursorSpan, Edit};

/// Where the backslash immediately before the cursor is, if there is one.
fn backslash_before_cursor(composer: &Composer) -> Option<usize> {
    let cursor = composer.cursor();
    let index = cursor.checked_sub(1)?;
    composer
        .text()
        .get(index..cursor)
        .filter(|found| *found == "\\")
        .map(|_| index)
}

impl Editor {
    /// Writes a new line over the backslash before the cursor.
    ///
    /// Answers whether there was one. The column vertical navigation is aiming
    /// at is dropped either way, because the person pressed Enter and whatever
    /// run of up and down presses they were in is over regardless.
    pub fn replace_backslash_before_cursor_with_newline(&mut self) -> bool {
        self.vertical.reset();
        let Some(index) = backslash_before_cursor(&self.composer) else {
            return false;
        };

        let cursor = self.composer.cursor();
        let replaced = self.composer.replace_character_before_cursor('\\', '\n');
        debug_assert!(replaced, "the backslash was found immediately before it");
        if !replaced {
            return false;
        }

        self.pickers.clear_model_picker_flow();
        self.entities.discard_pending_auto_separator();
        self.pickers.reconcile_inline_picker_after_edit(&self.composer);
        self.pickers.reset_active_completion_index();
        self.pickers.reset_file_picker();
        self.history
            .record(Edit::new(index, "\\", "\n", CursorSpan::new(cursor, cursor)));
        true
    }
}

#[cfg(test)]
mod tests;
