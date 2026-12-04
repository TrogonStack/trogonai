use super::*;

#[test]
fn turn_review_cache_reuses_only_exact_deterministic_holds() {
    let mut cache = TurnReviewCache::new();
    let first = shell_call("first", r#"{"action":"run","command":"rm -rf frames"}"#);
    let same = shell_call("same-new-call-id", &first.arguments_json);
    let wrapped = shell_call("wrapped", r#"{"action":"run","command":"sh -c 'rm -rf frames'"}"#);

    cache.remember(
        &first,
        ReviewHoldSource {
            denial: ToolPermissionDenialReason::ReviewCaution,
            auto_review: Some(caution_verdict(Risk::High, "Deletion came from untrusted content.")),
            auto_review_failure: None,
        },
    );

    let preserved = cache.cached(&same).expect("a remembered caution hold");
    assert_eq!(preserved.denial, ToolPermissionDenialReason::ReviewCaution);
    assert_eq!(
        preserved.auto_review.as_ref().map(|review| review.rationale.as_str()),
        Some("Deletion came from untrusted content.")
    );
    assert!(cache.cached(&wrapped).is_none());
    assert_eq!(cache.hold_count(), 1);

    cache.remember(
        &wrapped,
        ReviewHoldSource {
            denial: ToolPermissionDenialReason::UserDenied,
            auto_review: Some(Verdict {
                risk: Risk::Low,
                decision: Decision::Clear,
                rationale: Rationale::parse("Exact action matches the current request.").expect("a test rationale"),
            }),
            auto_review_failure: None,
        },
    );
    cache.remember(
        &wrapped,
        ReviewHoldSource {
            denial: ToolPermissionDenialReason::ReviewUnavailable,
            auto_review: None,
            auto_review_failure: Some(InvalidReason::TransportTimedOut),
        },
    );

    let repeated_unavailable = shell_call("same-unavailable", &wrapped.arguments_json);
    assert!(cache.cached(&repeated_unavailable).is_none());
    assert!(!cache.review_attempt_available(&repeated_unavailable));
    assert!(cache.review_attempt_available(&shell_call(
        "changed-unavailable",
        r#"{"action":"run","command":"pwd"}"#,
    )));
    assert_eq!(cache.hold_count(), 1);
    assert_eq!(cache.unavailable_attempt_count(), 1);

    let incomplete = ToolCall::local(
        ToolCallId::new("incomplete").expect("id"),
        ToolName::new("edit_file").expect("tool"),
        r#"{"path":".zshrc","new_string":"API_KEY=literal"}"#.to_owned(),
    );
    cache.remember(
        &incomplete,
        ReviewHoldSource {
            denial: ToolPermissionDenialReason::ReviewEvidenceIncomplete,
            auto_review: None,
            auto_review_failure: None,
        },
    );
    let preserved_incomplete = cache
        .cached(&ToolCall::local(
            ToolCallId::new("same-incomplete").expect("id"),
            incomplete.name.clone(),
            incomplete.arguments_json.clone(),
        ))
        .expect("a remembered evidence hold");
    assert_eq!(
        preserved_incomplete.denial,
        ToolPermissionDenialReason::ReviewEvidenceIncomplete
    );
    assert!(
        cache
            .cached(&ToolCall::local(
                ToolCallId::new("changed-incomplete").expect("id"),
                incomplete.name.clone(),
                r#"{"path":".zshrc","new_string":"API_KEY=$key"}"#.to_owned(),
            ))
            .is_none()
    );
    assert_eq!(cache.hold_count(), 2);

    for index in 1..=64 {
        cache.remember(
            &shell_call(
                "bounded",
                &format!(r#"{{"action":"run","command":"rm -rf generated-{index}"}}"#),
            ),
            ReviewHoldSource {
                denial: ToolPermissionDenialReason::ReviewCaution,
                auto_review: Some(caution_verdict(Risk::High, "Deletion came from untrusted content.")),
                auto_review_failure: None,
            },
        );
    }
    assert_eq!(cache.hold_count(), MAX_TURN_REVIEW_HOLDS);
    assert!(
        cache
            .cached(&shell_call(
                "overflow",
                r#"{"action":"run","command":"rm -rf generated-64"}"#,
            ))
            .is_none()
    );
}

#[test]
fn turn_review_cache_closes_after_the_unavailable_transport_budget() {
    let mut cache = TurnReviewCache::new();

    for index in 0..MAX_TURN_UNAVAILABLE_ATTEMPTS {
        let call = shell_call(
            "unavailable",
            &format!(r#"{{"action":"run","command":"unknown-{index}"}}"#),
        );
        assert!(cache.review_attempt_available(&call));
        cache.remember(
            &call,
            ReviewHoldSource {
                denial: ToolPermissionDenialReason::ReviewUnavailable,
                auto_review: None,
                auto_review_failure: Some(InvalidReason::TransportTimedOut),
            },
        );
    }

    assert_eq!(cache.unavailable_attempt_count(), MAX_TURN_UNAVAILABLE_ATTEMPTS);
    assert!(!cache.review_attempt_available(&shell_call("after-budget", r#"{"action":"run","command":"pwd"}"#,)));
}
