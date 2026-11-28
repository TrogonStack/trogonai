//! Copying text by asking the JavaScript embedder.
//!
//! There is no system pasteboard inside a WebAssembly module, so the embedder
//! is asked and answers whether it copied. A browser that refuses the copy is
//! not an unsupported host: the caller keeps the selection, which is why a
//! refusal is [`ClipboardError::Failed`] rather than
//! [`ClipboardError::Unsupported`].

use async_trait::async_trait;

use crate::clipboard::{Clipboard, ClipboardError};

/// What the embedder is asked when the runtime has text for the clipboard.
pub trait ClipboardHost {
    /// Returns `1` when the embedder copied it, and anything else when not.
    fn copy_text(&self, text: &str) -> i32;
}

/// Copies text by asking the embedder.
#[derive(Debug, Clone, Copy, Default)]
pub struct JsHostClipboard<H> {
    host: H,
}

impl<H: ClipboardHost> JsHostClipboard<H> {
    /// Copies through this embedder.
    pub const fn new(host: H) -> Self {
        Self { host }
    }

    /// Asks the embedder to copy, and reports whether it answered `1`.
    ///
    /// The type parameter is that substitution here, so the tests that pin exact bytes and
    /// rejection behaviour run against the same code the boundary calls.
    pub fn copy_now(&self, text: &str) -> bool {
        self.host.copy_text(text) == 1
    }
}

#[async_trait]
impl<H: ClipboardHost + Send + Sync> Clipboard for JsHostClipboard<H> {
    async fn copy(&self, text: &str) -> Result<(), ClipboardError> {
        if self.copy_now(text) {
            Ok(())
        } else {
            Err(ClipboardError::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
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
}
