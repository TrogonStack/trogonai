use super::*;

#[test]
fn a_reason_is_short_text_somebody_can_read() {
    assert_eq!(
        CancellationReason::new("the parent stopped it")
            .expect("a reason is text")
            .as_str(),
        "the parent stopped it"
    );
    assert_eq!(
        CancellationReason::new("the parent stopped it")
            .expect("a reason is text")
            .to_string(),
        "the parent stopped it"
    );
    assert_eq!(CancellationReason::new(""), None);
    assert_eq!(CancellationReason::new("a\0b"), None);
    let long = "r".repeat(ModelFailureDiagnostic::MAX_BYTES + 1);
    assert_eq!(
        CancellationReason::new(long.clone())
            .expect("a cancellation reason has no reference byte ceiling")
            .as_str(),
        long
    );
}

#[test]
fn a_code_and_a_detail_are_joined_so_a_reader_sees_both() {
    assert_eq!(
        CancellationReason::diagnostic("provider_http_error", "502 from upstream")
            .expect("a code and a detail make a reason")
            .as_str(),
        "provider_http_error: 502 from upstream"
    );
}

#[test]
fn a_detail_too_long_to_fit_costs_detail_rather_than_the_whole_reason() {
    let code = "provider_http_error";
    let reason = CancellationReason::diagnostic(code, &"d".repeat(1024)).expect("a long detail is cut, not refused");
    assert_eq!(reason.as_str().len(), ModelFailureDiagnostic::MAX_BYTES);
    assert!(reason.as_str().starts_with("provider_http_error: d"));
}

#[test]
fn a_detail_that_cannot_go_to_a_model_is_dropped_and_the_code_stands_alone() {
    assert_eq!(
        CancellationReason::diagnostic("provider_http_error", "before\0after")
            .expect("the code is still worth recording")
            .as_str(),
        "provider_http_error"
    );
}

#[test]
fn an_empty_code_with_no_usable_detail_is_no_reason_at_all() {
    assert_eq!(CancellationReason::diagnostic("", "\0"), None);
    assert_eq!(CancellationReason::diagnostic("", ""), None);
}

#[test]
fn a_code_with_no_room_left_for_a_detail_is_cut_to_the_budget() {
    let code = "c".repeat(ModelFailureDiagnostic::MAX_BYTES + 10);
    let reason = CancellationReason::diagnostic(&code, "detail that will not fit")
        .expect("an over-long code is cut, not refused");
    assert_eq!(reason.as_str().len(), ModelFailureDiagnostic::MAX_BYTES);
}

#[test]
fn cutting_a_detail_never_splits_a_character() {
    let code = "e";
    let reason =
        CancellationReason::diagnostic(code, &"é".repeat(1024)).expect("a multi-byte detail is cut on a boundary");
    assert!(reason.as_str().len() <= ModelFailureDiagnostic::MAX_BYTES);
    assert!(reason.as_str().ends_with('é'));
}

#[test]
fn evidence_nobody_gave_is_not_evidence() {
    assert_eq!(RootUserEvidence::new(Vec::new()), None);
    assert_eq!(RootUserEvidence::new(vec![String::new()]), None);
}

#[test]
fn messages_a_caller_will_not_vouch_for_are_dropped_rather_than_kept() {
    assert_eq!(RootUserEvidence::claimed(&["what they said".to_owned()], false), None);
    assert_eq!(
        RootUserEvidence::claimed(&["what they said".to_owned()], true)
            .expect("a vouched-for message is evidence")
            .messages(),
        ["what they said"]
    );
}

#[test]
fn a_claim_with_nothing_behind_it_is_not_evidence() {
    assert_eq!(RootUserEvidence::claimed(&[], true), None);
    assert_eq!(
        RootUserEvidence::claimed(&["x".repeat(MAX_ROOT_USER_EVIDENCE_BYTES + 1)], true),
        None
    );
}

#[test]
fn evidence_is_bounded_across_every_message_and_not_one_at_a_time() {
    let half = "w".repeat(MAX_ROOT_USER_EVIDENCE_BYTES / 2);
    let evidence = RootUserEvidence::new(vec![half.clone(), half.clone()]).expect("that is the budget");
    assert_eq!(evidence.messages().len(), 2);
    assert_eq!(
        RootUserEvidence::new(vec![half.clone(), half.clone(), "one more".to_owned()]),
        None
    );
}
