use super::*;

#[test]
fn a_failure_notice_masks_secrets_and_drops_terminal_controls() {
    let notice = failure_notice(&ProviderError::BadRequest(
        "API_KEY=abcdefghijklmnop \u{1b}[2Jrefused".to_owned(),
    ));
    assert!(notice.starts_with("request failed: "), "{notice}");
    assert!(notice.contains("refused"), "{notice}");
    assert!(!notice.contains("abcdefghijklmnop"), "{notice}");
    assert!(!notice.contains('\u{1b}'), "{notice}");
}
