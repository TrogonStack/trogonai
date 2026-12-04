use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{ClipboardError, trace::ScopeFilter};

use super::*;

#[derive(Default)]
struct RecordingClipboard {
    copied: Mutex<String>,
    succeeds: bool,
}

#[async_trait]
impl Clipboard for RecordingClipboard {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        if !self.succeeds {
            return Err(ClipboardError::Failed);
        }
        self.copied.lock().expect("clipboard lock").push_str(text);
        Ok(())
    }
}

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn selected_editor() -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text("alpha beta");
    editor.begin_selection(0);
    editor.extend_selection("alpha".len());
    editor
}

#[test]
fn selection_clipboard_operations_copy_before_cut() {
    let clipboard = RecordingClipboard {
        succeeds: true,
        ..RecordingClipboard::default()
    };
    let mut editor = selected_editor();

    assert_eq!(block_on(copy_selection(&editor, &clipboard)), ClipboardResult::Copied);
    assert_eq!(clipboard.copied.lock().expect("clipboard lock").as_str(), "alpha");
    assert_eq!(editor.composer().text(), "alpha beta");

    clipboard.copied.lock().expect("clipboard lock").clear();
    assert_eq!(
        block_on(cut_selection(&mut editor, &tracer(), None, &clipboard)),
        ClipboardResult::Cut
    );
    assert_eq!(clipboard.copied.lock().expect("clipboard lock").as_str(), "alpha");
    assert_eq!(editor.composer().text(), " beta");
    assert!(editor.undo(&tracer()));
    assert_eq!(editor.composer().text(), "alpha beta");
}

#[test]
fn failed_clipboard_copy_preserves_selection_and_text() {
    let clipboard = RecordingClipboard::default();
    let mut editor = selected_editor();

    assert_eq!(
        block_on(cut_selection(&mut editor, &tracer(), None, &clipboard)),
        ClipboardResult::CopyFailed
    );
    assert_eq!(editor.composer().text(), "alpha beta");
    assert_eq!(editor.selected_text(), Some("alpha"));
}

#[test]
fn no_selection_does_not_touch_the_clipboard() {
    let clipboard = RecordingClipboard {
        succeeds: true,
        ..RecordingClipboard::default()
    };
    let editor = Editor::new();

    assert_eq!(block_on(copy_selection(&editor, &clipboard)), ClipboardResult::Inactive);
    assert!(clipboard.copied.lock().expect("clipboard lock").is_empty());
}
