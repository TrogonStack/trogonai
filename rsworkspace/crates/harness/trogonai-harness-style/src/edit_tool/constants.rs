/// The name the model calls the tool by.
pub const EDIT_TOOL_NAME: &str = "edit";

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Edit a text file in the workspace by replacing `old_text` with `new_text`. \
`old_text` must match exactly one place in the file, character for character, including whitespace; \
nothing is changed when it matches no place or more than one.";

/// The argument holding the text to replace.
pub(super) const OLD_TEXT_FIELD: &str = "old_text";

/// What the model is told `old_text` is.
pub(super) const OLD_TEXT_DESCRIPTION: &str = "The exact text to replace, matching one place in the file.";

/// The argument holding the replacement.
pub(super) const NEW_TEXT_FIELD: &str = "new_text";

/// What the model is told `new_text` is.
pub(super) const NEW_TEXT_DESCRIPTION: &str = "The text that takes its place.";
