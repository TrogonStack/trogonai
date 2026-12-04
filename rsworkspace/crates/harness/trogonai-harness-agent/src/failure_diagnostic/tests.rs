use super::*;

#[test]
fn text_that_names_itself_is_left_to_speak_for_itself() {
    assert_eq!(
        external_failure_diagnostic("ProviderError: upstream reset", "stream").as_str(),
        "ProviderError: upstream reset"
    );
    assert_eq!(
        external_failure_diagnostic("connection_reset", "stream").as_str(),
        "connection_reset"
    );
}

#[test]
fn prose_is_told_which_stage_it_came_from() {
    assert_eq!(
        external_failure_diagnostic("connection reset by peer", "stream").as_str(),
        "stream: connection reset by peer"
    );
    assert_eq!(
        external_failure_diagnostic("we tried, however: it failed", "stream").as_str(),
        "stream: we tried, however: it failed",
        "a colon inside a sentence does not make the sentence an identifier"
    );
    assert_eq!(
        external_failure_diagnostic(": nothing before the colon", "stream").as_str(),
        "stream: : nothing before the colon"
    );
}

#[test]
fn nothing_at_all_still_says_something() {
    assert_eq!(external_failure_diagnostic("", "stream").as_str(), "stream");
    assert_eq!(external_failure_diagnostic("  \t\r\n ", "stream").as_str(), "stream");
}

#[test]
fn a_secret_never_reaches_the_status_line() {
    let line = external_failure_diagnostic("rejected sk-abcdefghijklmnopqrstuvwx", "stream");
    assert!(!line.as_str().contains("abcdefghijklmnopqrstuvwx"));
    assert!(line.as_str().contains("[redacted]"));
}

#[test]
fn escape_sequences_are_printed_rather_than_obeyed() {
    let line = external_failure_diagnostic("boom\u{1b}[2Jgone", "stream");
    assert!(!line.as_str().contains('\u{1b}'));
    assert!(line.as_str().contains("boom"));
}

#[test]
fn a_long_provider_paragraph_is_capped() {
    let line = external_failure_diagnostic(&"x".repeat(4096), "stream");
    assert!(line.as_str().len() <= ModelFailureDiagnostic::MAX_BYTES);
}

#[test]
fn a_completion_that_said_nothing_falls_back() {
    let completion = ProviderCompletion::default();
    assert_eq!(provider_completion_diagnostic(&completion, "route").as_str(), "route");
}

#[test]
fn an_http_failure_reads_as_the_gateway_writes_it() {
    assert_eq!(
        http_failure_diagnostic(HttpStatus::new(429), "slow down").as_str(),
        recovery_diagnostic(HttpStatus::new(429), "slow down")
    );
}
