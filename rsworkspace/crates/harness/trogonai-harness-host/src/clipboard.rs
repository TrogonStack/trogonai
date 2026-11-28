//! The system clipboard.

use std::path::Path;

use async_trait::async_trait;

/// Why a copy did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardError {
    /// This host has no clipboard, or none that takes this kind of value.
    #[error("this host has no clipboard for that")]
    Unsupported,
    /// A clipboard is there and refused the value.
    #[error("the clipboard refused the copy")]
    Failed,
}

/// Puts things on the system clipboard.
///
/// Mirrors `host.Clipboard`, whose calls each answer with a `bool` beside an
/// error: `false` for "no clipboard here", `error.CopyFailed` for "there is one
/// and it said no". Those are two arms of one answer, so they are one error
/// here. An `Ok` that means nothing happened is an `Ok` callers forget to read.
#[async_trait]
pub trait Clipboard: Send + Sync {
    /// Copies text.
    async fn copy(&self, text: &str) -> Result<(), ClipboardError>;

    /// Copies a reference to a file, so that pasting elsewhere yields the file
    /// rather than its path as text.
    async fn copy_file(&self, path: &Path) -> Result<(), ClipboardError> {
        let _ = path;
        Err(ClipboardError::Unsupported)
    }

    /// Reads an image off the clipboard, as the bytes of an image file.
    ///
    /// `Ok(None)` means there is a clipboard here and no image on it, which is
    /// the ordinary answer to a paste nobody copied a picture for. The error is
    /// kept for the clipboard that is not there at all and the one that broke.
    ///
    /// Defaulted for the same reason [`Clipboard::copy_file`] is: a host can
    /// have a clipboard for text and nothing that hands over pictures.
    async fn image(&self) -> Result<Option<Vec<u8>>, ClipboardError> {
        Err(ClipboardError::Unsupported)
    }
}

/// A clipboard for hosts without one.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoClipboard;

#[async_trait]
impl Clipboard for NoClipboard {
    async fn copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clipboard that takes text and knows nothing about files.
    #[derive(Default)]
    struct TextOnly;

    #[async_trait]
    impl Clipboard for TextOnly {
        async fn copy(&self, _text: &str) -> Result<(), ClipboardError> {
            Ok(())
        }
    }

    #[test]
    fn a_clipboard_that_takes_text_need_not_take_files() {
        let taken = futures_executor::block_on(TextOnly.copy("trogonai"));
        assert!(taken.is_ok());

        let refused = futures_executor::block_on(TextOnly.copy_file(Path::new("/tmp/notes.md")));
        assert_eq!(refused, Err(ClipboardError::Unsupported));
    }

    #[test]
    fn a_clipboard_that_takes_text_need_not_hand_over_pictures() {
        let refused = futures_executor::block_on(TextOnly.image());
        assert_eq!(refused, Err(ClipboardError::Unsupported));
    }

    #[test]
    fn a_host_without_a_clipboard_says_so_rather_than_reporting_a_failure() {
        let refused = futures_executor::block_on(NoClipboard.copy("trogonai"));
        assert_eq!(
            refused,
            Err(ClipboardError::Unsupported),
            "nothing was tried, so nothing failed"
        );
    }
}
