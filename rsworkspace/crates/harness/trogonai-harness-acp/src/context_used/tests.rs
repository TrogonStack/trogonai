use super::*;

fn usage(input: Option<u64>, output: Option<u64>) -> ProviderUsage {
    ProviderUsage {
        input_tokens: input,
        output_tokens: output,
        ..ProviderUsage::default()
    }
}

#[test]
fn a_complete_report_replaces_the_previous_value() {
    let used = ContextUsed::NONE
        .after(usage(Some(30), Some(7)))
        .after(usage(Some(1), Some(1)));
    assert_eq!(used.reported(), Some(2));
}

#[test]
fn a_partial_report_keeps_the_previous_value() {
    let used = ContextUsed::NONE
        .after(usage(Some(30), Some(7)))
        .after(usage(Some(40), None))
        .after(usage(None, Some(3)));
    assert_eq!(used.reported(), Some(37));
}

#[test]
fn nothing_reported_is_no_value() {
    assert_eq!(ContextUsed::NONE.after(usage(None, None)).reported(), None);
    assert_eq!(ContextUsed::NONE.after(usage(Some(0), Some(0))).reported(), None);
}

#[test]
fn an_overflowing_report_saturates() {
    let used = ContextUsed::NONE.after(usage(Some(u64::MAX), Some(1)));
    assert_eq!(used.reported(), Some(u64::MAX));
}

#[test]
fn the_input_is_the_last_complete_reports_own() {
    let used = ContextUsed::NONE
        .after(usage(Some(30), Some(7)))
        .after(usage(Some(40), None))
        .after(usage(Some(12), Some(3)));
    assert_eq!(used.input(), Some(12));
    assert_eq!(ContextUsed::NONE.input(), None);
    assert_eq!(ContextUsed::NONE.after(usage(Some(0), Some(0))).input(), None);
    assert_eq!(ContextUsed::NONE.after(usage(Some(0), Some(5))).input(), Some(0));
}
