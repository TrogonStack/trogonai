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
