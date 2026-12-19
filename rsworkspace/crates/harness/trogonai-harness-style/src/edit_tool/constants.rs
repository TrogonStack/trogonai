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

/// What the model is told the Pi form of the tool does.
pub(super) const PI_DESCRIPTION: &str = "Edit one text file in the workspace by replacing listed pieces of its original text. \
Each `oldText` must match one place in that original file and must not overlap another replacement in the same call.";

/// The argument holding the list of replacements.
pub(super) const PI_EDITS_FIELD: &str = "edits";

/// What the model is told `edits` is.
pub(super) const PI_EDITS_DESCRIPTION: &str =
    "One or more replacements. Every item is matched against the file as it was before this call.";

/// The replacement item's search text.
pub(super) const PI_OLD_TEXT_FIELD: &str = "oldText";

/// What the model is told `oldText` is.
pub(super) const PI_OLD_TEXT_DESCRIPTION: &str =
    "The text to find in the original file. It must match one place and not overlap another item.";

/// The replacement item's new text.
pub(super) const PI_NEW_TEXT_FIELD: &str = "newText";

/// What the model is told `newText` is.
pub(super) const PI_NEW_TEXT_DESCRIPTION: &str = "The text that takes the matched place.";
