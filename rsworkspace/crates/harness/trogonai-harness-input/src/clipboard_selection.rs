//! Copying and cutting the composer's selected text.

use trogonai_harness_host::{Clipboard, Tracer};

use crate::{Editor, ImageBlocks};

/// What a selection clipboard operation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardResult {
    /// There was no selected text.
    Inactive,
    /// The selected text was copied.
    Copied,
    /// The selected text was copied and removed.
    Cut,
    /// The clipboard did not accept the selected text.
    CopyFailed,
    /// The clipboard accepted the text, but the selection could not be removed.
    DeleteFailed,
}

/// Copies the selected text without changing the editor.
pub async fn copy_selection(editor: &Editor, clipboard: &dyn Clipboard) -> ClipboardResult {
    let Some(selected) = editor.selected_text() else {
        return ClipboardResult::Inactive;
    };
    if clipboard.copy(selected).await.is_err() {
        return ClipboardResult::CopyFailed;
    }
    ClipboardResult::Copied
}

/// Copies the selected text, then removes it from the editor.
pub async fn cut_selection(
    editor: &mut Editor,
    tracer: &Tracer,
    images: Option<&mut ImageBlocks>,
    clipboard: &dyn Clipboard,
) -> ClipboardResult {
    let Some(selected) = editor.selected_text() else {
        return ClipboardResult::Inactive;
    };
    if clipboard.copy(selected).await.is_err() {
        return ClipboardResult::CopyFailed;
    }
    if !editor.delete_selection(tracer, images) {
        return ClipboardResult::DeleteFailed;
    }
    ClipboardResult::Cut
}

#[cfg(test)]
mod tests;
