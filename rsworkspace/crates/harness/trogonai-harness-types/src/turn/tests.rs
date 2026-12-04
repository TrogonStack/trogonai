use super::*;

#[test]
fn only_tool_calls_continue_the_loop() {
    assert!(FinishReason::ToolCalls.expects_tool_results());
    assert!(FinishReason::Stop.is_terminal());
    assert!(FinishReason::Other.is_terminal());
    assert!(FinishReason::ProviderError.is_terminal());
}

#[test]
fn every_reason_round_trips_through_its_label() {
    for reason in [
        FinishReason::Stop,
        FinishReason::Length,
        FinishReason::ContentFilter,
        FinishReason::ToolCalls,
        FinishReason::ProviderError,
        FinishReason::Other,
    ] {
        assert_eq!(FinishReason::parse(reason.label()), Some(reason));
    }
}

#[test]
fn a_reason_outside_the_domain_does_not_parse() {
    for raw in ["", "future-reason", "Stop", "tool_calls", "content_filter"] {
        assert_eq!(FinishReason::parse(raw), None, "{raw}");
    }
}

#[test]
fn the_legacy_spellings_are_accepted_only_by_the_legacy_parser() {
    assert_eq!(FinishReason::parse_legacy("tool_calls"), Some(FinishReason::ToolCalls));
    assert_eq!(
        FinishReason::parse_legacy("content_filter"),
        Some(FinishReason::ContentFilter)
    );
    assert_eq!(
        FinishReason::parse_legacy("stop"),
        Some(FinishReason::Stop),
        "the legacy parser is a superset"
    );
    assert_eq!(FinishReason::parse_legacy("future-reason"), None);
}
