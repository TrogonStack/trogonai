//! Input-routing decisions that belong below the composition root.

use crate::runtime::Runtime;

/// Which surfaces currently compete for terminal input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProjectMcpPromptInputState {
    /// Whether a project MCP prompt is active.
    pub active: bool,
    /// Whether a question prompt owns input.
    pub question_active: bool,
    /// Whether an approval prompt owns input.
    pub approval_active: bool,
    /// Whether a subagent view owns input.
    pub subagent_active: bool,
    /// Whether a settings or command menu owns input.
    pub menu_active: bool,
    /// Whether MCP authentication owns input.
    pub authentication_active: bool,
}

/// Whether a project MCP prompt may take terminal input now.
///
/// The prompt waits until every existing modal owner has released input.
#[must_use]
pub const fn project_mcp_prompt_may_own_input(state: ProjectMcpPromptInputState) -> bool {
    state.active
        && !state.question_active
        && !state.approval_active
        && !state.subagent_active
        && !state.menu_active
        && !state.authentication_active
}

/// Surfaces that prevent Ctrl+P from lending out the composer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelPickerShortcutBlockers {
    /// A settings or help menu owns input.
    pub menu_active: bool,
    /// A skills catalog owns input.
    pub skills_active: bool,
    /// A session catalog owns input.
    pub session_active: bool,
    /// An MCP catalog owns input.
    pub mcp_active: bool,
    /// Authentication owns input.
    pub authentication_active: bool,
    /// A full transcript view owns input.
    pub full_transcript_active: bool,
    /// A question or approval decision owns input.
    pub decision_active: bool,
}

impl ModelPickerShortcutBlockers {
    /// Whether another surface already owns the keyboard.
    #[must_use]
    pub const fn any(self) -> bool {
        self.menu_active
            || self.skills_active
            || self.session_active
            || self.mcp_active
            || self.authentication_active
            || self.full_transcript_active
            || self.decision_active
    }
}

/// What Ctrl+P did at the model-catalog boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPickerShortcutOutcome {
    /// A draft was stashed and the catalog opened.
    Opened,
    /// The open catalog closed and returned its borrowed composer.
    Closed,
    /// Another modal surface retained input.
    Blocked,
}

/// Toggles the Ctrl+P model catalog while preserving the live draft.
///
/// Opening failure restores the draft before the error is returned. Closing an
/// ordinary `/model` catalog has no stash to restore and remains a plain close.
///
/// # Errors
///
/// Returns the catalog opener's error after restoring the borrowed composer.
pub fn toggle_model_picker_shortcut<E>(
    runtime: &mut Runtime,
    catalog_active: bool,
    blockers: ModelPickerShortcutBlockers,
    open_catalog: impl FnOnce() -> Result<(), E>,
    close_catalog: impl FnOnce(),
) -> Result<ModelPickerShortcutOutcome, E> {
    if catalog_active {
        close_catalog();
        runtime.restore_model_picker_draft();
        return Ok(ModelPickerShortcutOutcome::Closed);
    }
    if blockers.any() {
        return Ok(ModelPickerShortcutOutcome::Blocked);
    }

    runtime.stash_model_picker_draft();
    if let Err(error) = open_catalog() {
        runtime.restore_model_picker_draft();
        return Err(error);
    }
    Ok(ModelPickerShortcutOutcome::Opened)
}

/// Closes a shortcut-opened picker before a destructive global gesture.
///
/// Returns false for an ordinary composer or an inline `/model` flow.
pub fn exit_borrowed_model_picker(runtime: &mut Runtime, close_catalog: impl FnOnce()) -> bool {
    if !runtime.model_picker_draft_is_stashed() {
        return false;
    }
    close_catalog();
    runtime.restore_model_picker_draft();
    true
}

/// Applies a Ctrl+P catalog choice and always gives the composer back.
///
/// # Errors
///
/// Returns the model-selection error after closing and restoring the draft.
pub fn submit_borrowed_model_picker<T, E>(
    runtime: &mut Runtime,
    selected: T,
    apply_selection: impl FnOnce(T) -> Result<(), E>,
    close_catalog: impl FnOnce(),
) -> Result<bool, E> {
    if !runtime.model_picker_draft_is_stashed() {
        return Ok(false);
    }
    let result = apply_selection(selected);
    close_catalog();
    runtime.restore_model_picker_draft();
    result.map(|()| true)
}

/// Whether an image may be attached to the current composer.
///
/// The model catalog's query field cannot own image payloads.
#[must_use]
pub const fn model_catalog_allows_image_attachment(catalog_active: bool) -> bool {
    !catalog_active
}

#[cfg(test)]
mod tests;
