use std::sync::{Arc, Mutex};

use futures_executor::block_on;

use super::*;

/// An embedder that remembers the last text it was handed.
struct Capturing {
    answer: i32,
    captured: Arc<Mutex<String>>,
}

impl ClipboardHost for Capturing {
    fn copy_text(&self, text: &str) -> i32 {
        *self.captured.lock().expect("capture lock") = text.to_owned();
        self.answer
    }
}

#[test]
fn js_host_clipboard_preserves_selection_when_the_browser_rejects_copy() {
    let clipboard = JsHostClipboard::new(Capturing {
        answer: 0,
        captured: Arc::new(Mutex::new(String::new())),
    });

    assert!(!clipboard.copy_now("draft"));
    assert_eq!(
        block_on(clipboard.copy("draft")),
        Err(ClipboardError::Failed),
        "a refusal is a failed copy, not a missing clipboard"
    );
}

#[test]
fn js_host_clipboard_forwards_the_exact_selected_bytes() {
    let captured = Arc::new(Mutex::new(String::new()));
    let clipboard = JsHostClipboard::new(Capturing {
        answer: 1,
        captured: Arc::clone(&captured),
    });

    assert!(clipboard.copy_now("selected text"));
    assert_eq!(captured.lock().expect("capture lock").as_str(), "selected text");
    assert!(block_on(clipboard.copy("selected text")).is_ok());
}
