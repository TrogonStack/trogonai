//! The one owner of what is being typed and what is open over it.

use trogonai_harness_commands::HelpMenu;
use trogonai_harness_config::{Menu as SettingsMenu, StatuslineMenu, statusline_menu};
use trogonai_harness_input::{
    BracketedPaste, ComposerStash, ComposerView, Editor, Gestures, KillRing, MoveIntent, PromptHistory, Resetting,
    ScalarStream,
};
use trogonai_harness_session::usage_menu::State as UsageMenu;
use trogonai_harness_workspace::DirectoryMenu;

/// Everything the person is in the middle of, and nothing about how it looks.
#[derive(Debug)]
pub struct Runtime {
    editor: Editor,
    prompts: PromptHistory,
    kill_ring: KillRing,
    paste: BracketedPaste,
    scalar: ScalarStream,
    gestures: Gestures,
    slash_menu_categories: bool,
    help_menu: HelpMenu,
    settings_menu: SettingsMenu,
    statusline_menu: StatuslineMenu,
    usage_menu: UsageMenu,
    workspace_menu: DirectoryMenu,
    model_picker_draft: Option<ComposerStash>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Runtime {
    /// Nothing typed, nothing remembered, and no menu open.
    ///
    /// The status-line choice menu is handed the table it picks from here
    /// rather than being left to find it later, because a menu without its
    /// choices is a menu that opens onto nothing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            editor: Editor::new(),
            prompts: PromptHistory::default(),
            kill_ring: KillRing::default(),
            paste: BracketedPaste::default(),
            scalar: ScalarStream::default(),
            gestures: Gestures::default(),
            slash_menu_categories: true,
            help_menu: HelpMenu::default(),
            settings_menu: SettingsMenu::default(),
            statusline_menu: statusline_menu(),
            usage_menu: UsageMenu::default(),
            workspace_menu: DirectoryMenu::closed(),
            model_picker_draft: None,
        }
    }

    /// The composer, and everything written against its text.
    #[must_use]
    pub const fn editor(&self) -> &Editor {
        &self.editor
    }

    /// The composer, to type into.
    pub const fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    /// The prompts already sent, which the up arrow walks back through.
    #[must_use]
    pub const fn prompts(&self) -> &PromptHistory {
        &self.prompts
    }

    /// The prompts already sent, to record into or recall from.
    pub const fn prompts_mut(&mut self) -> &mut PromptHistory {
        &mut self.prompts
    }

    /// What was cut out and not yet put back.
    #[must_use]
    pub const fn kill_ring(&self) -> &KillRing {
        &self.kill_ring
    }

    /// The bracketed paste being read in, if one is.
    #[must_use]
    pub const fn paste(&self) -> &BracketedPaste {
        &self.paste
    }

    /// The bracketed paste being read in, to feed the next chunk to.
    pub const fn paste_mut(&mut self) -> &mut BracketedPaste {
        &mut self.paste
    }

    /// The character being assembled from partial reads.
    #[must_use]
    pub const fn scalar(&self) -> &ScalarStream {
        &self.scalar
    }

    /// The character being assembled, to feed the next byte to.
    pub const fn scalar_mut(&mut self) -> &mut ScalarStream {
        &mut self.scalar
    }

    /// The gestures waiting on a second press to confirm them.
    #[must_use]
    pub const fn gestures(&self) -> &Gestures {
        &self.gestures
    }

    /// The gestures waiting on a second press, to record one against.
    pub const fn gestures_mut(&mut self) -> &mut Gestures {
        &mut self.gestures
    }

    /// Whether the slash menu groups its commands under headings.
    #[must_use]
    pub const fn slash_menu_categories(&self) -> bool {
        self.slash_menu_categories
    }

    /// The browse through every command the runtime has.
    #[must_use]
    pub const fn help_menu(&self) -> &HelpMenu {
        &self.help_menu
    }

    /// The browse through every command, to open or move within.
    pub const fn help_menu_mut(&mut self) -> &mut HelpMenu {
        &mut self.help_menu
    }

    /// The walk through the settings and what each one is set to.
    #[must_use]
    pub const fn settings_menu(&self) -> &SettingsMenu {
        &self.settings_menu
    }

    /// The pick between the things the status line can say.
    #[must_use]
    pub const fn statusline_menu(&self) -> &StatuslineMenu {
        &self.statusline_menu
    }

    /// The usage report, and which row of it is being read.
    #[must_use]
    pub const fn usage_menu(&self) -> &UsageMenu {
        &self.usage_menu
    }

    /// The pick between the directories the runtime is allowed to work in.
    #[must_use]
    pub const fn workspace_menu(&self) -> &DirectoryMenu {
        &self.workspace_menu
    }

    /// The composer pieces moved together while a catalog borrows the field.
    pub const fn composer_stash_view(&mut self) -> ComposerView<'_> {
        ComposerView {
            editor: &mut self.editor,
            prompts: &mut self.prompts,
        }
    }

    /// Whether the model catalog currently owns the live composer.
    #[must_use]
    pub const fn model_picker_draft_is_stashed(&self) -> bool {
        self.model_picker_draft.is_some()
    }

    /// Moves the current draft aside for the model catalog.
    ///
    /// A stranded earlier stash is restored before the new capture, preserving
    /// the draft instead of overwriting it.
    pub fn stash_model_picker_draft(&mut self) {
        self.restore_model_picker_draft();
        self.model_picker_draft = Some(ComposerStash::capture(self.composer_stash_view()));
    }

    /// Restores a draft borrowed by the model catalog.
    ///
    /// Returns whether a draft was present.
    pub fn restore_model_picker_draft(&mut self) -> bool {
        let Some(stash) = self.model_picker_draft.take() else {
            return false;
        };
        stash.restore(self.composer_stash_view());
        true
    }

    /// Everything a clear or a new session has to let go of, in one borrow.
    ///
    /// The menus are not in it.
    pub const fn resetting(&mut self) -> Resetting<'_> {
        Resetting {
            editor: &mut self.editor,
            prompts: &mut self.prompts,
            kill_ring: &mut self.kill_ring,
            paste: &mut self.paste,
            scalar: &mut self.scalar,
            gestures: &mut self.gestures,
        }
    }

    /// Moves the cursor the way `intent` asks, and answers whether it moved.
    pub fn move_cursor(&mut self, intent: MoveIntent) -> bool {
        self.editor.move_cursor(intent)
    }

    /// Ends the run of edits that undo would walk back as one.
    ///
    /// Whatever is typed next starts a new entry, so a person who stops typing,
    /// does something else and comes back does not undo both at once.
    pub fn history_boundary(&mut self) {
        self.editor.history_mut().clear();
    }
}

#[cfg(test)]
mod tests;
