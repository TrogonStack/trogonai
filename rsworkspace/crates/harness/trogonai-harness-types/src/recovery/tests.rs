use super::*;

fn retry(delay_seconds: u64, diagnostic: Option<&str>) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(4, 10),
        cause: ModelRecoveryCause::ProviderUnavailable,
        action: ModelRecoveryAction::RetryingRequest,
        delay: Duration::from_secs(delay_seconds),
        deadline: None,
        diagnostic: diagnostic.map(ModelFailureDiagnostic::new),
    }))
}

fn paused(cause: ModelRecoveryCause, attempt: Attempt) -> RouteRecoveryStatus {
    RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(PausedRecovery {
        attempt,
        cause,
        action: Some(ModelRecoveryAction::Paused),
        diagnostic: None,
    }))
}

#[test]
fn a_recovery_reports_the_attempt_its_own_state_is_about() {
    assert_eq!(retry(0, None).reported_attempt(), Some(Attempt::new(4, 10)));
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
            attempt: Attempt::new(4, 10),
        })
        .reported_attempt(),
        Some(Attempt::new(4, 10)),
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast).reported_attempt(),
        None,
    );
}

#[test]
fn a_retry_label_carries_the_diagnostic_the_status_owns() {
    let mut status = retry(
        4,
        Some("HTTP 503 · no_available_providers: No providers are currently available"),
    );
    let copied = status.clone();
    status.kind = RouteRecoveryKind::ManualRecoveredWithoutFast;
    assert_eq!(status.label(), "✓ recovered · Fast disabled");

    assert_eq!(
        copied.label(),
        "⚠ Provider unavailable · HTTP 503 · no_available_providers: No providers are currently available · retrying request in 4s",
    );
}

#[test]
fn a_retry_without_a_wait_or_a_diagnostic_says_only_what_it_knows() {
    assert_eq!(retry(0, None).label(), "⚠ Provider unavailable · retrying request",);
    assert_eq!(
        retry(0, Some("provider_error")).label(),
        "⚠ Provider unavailable · provider_error · retrying request",
    );
    assert_eq!(
        retry(7, None).label(),
        "⚠ Provider unavailable · retrying request in 7s",
    );
}

#[test]
fn a_sub_second_wait_is_not_announced_as_a_wait() {
    let mut status = retry(0, None);
    status.kind = RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(4, 10),
        cause: ModelRecoveryCause::ProviderUnavailable,
        action: ModelRecoveryAction::RetryingRequest,
        delay: Duration::from_millis(400),
        deadline: None,
        diagnostic: None,
    });

    assert_eq!(status.label(), "⚠ Provider unavailable · retrying request",);
}

#[test]
fn the_settled_kinds_read_as_finished_rather_than_as_progress() {
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
            attempt: Attempt::new(4, 10),
        })
        .label(),
        "✓ recovered · attempt 4",
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast).label(),
        "✓ recovered · Fast disabled",
    );
}

#[test]
fn losing_the_fast_route_reads_the_same_with_and_without_a_diagnostic() {
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRetryWithoutFast { diagnostic: None }).label(),
        "⚠ Provider route unavailable · continuing without Fast",
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRetryWithoutFast {
            diagnostic: Some(ModelFailureDiagnostic::new("HTTP 503")),
        })
        .label(),
        "⚠ Provider route unavailable · HTTP 503 · continuing without Fast",
    );
}

#[test]
fn an_unsafe_resume_names_the_half_of_the_turn_that_already_committed() {
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::AssistantOutput,
            diagnostic: None,
        })
        .label(),
        "⚠ Response interrupted · partial output preserved",
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::ToolStart,
            diagnostic: Some(ModelFailureDiagnostic::new("StreamInterrupted")),
        })
        .label(),
        "⚠ Tool state needs review · StreamInterrupted · context preserved",
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ContentFilter { diagnostic: None }).label(),
        "⚠ blocked · content filter",
    );
}

#[test]
fn a_pause_with_attempts_left_explains_itself_instead_of_counting() {
    assert_eq!(
        paused(ModelRecoveryCause::RateLimited, Attempt::new(3, 10)).label(),
        "⚠ Rate limited · server requested a longer wait · recovery paused · attempt 3",
    );
    assert_eq!(
        paused(ModelRecoveryCause::SystemResumed, Attempt::new(3, 10)).label(),
        "⚠ Mac woke from sleep · connection still unavailable · recovery paused · attempt 3",
    );
}

#[test]
fn a_pause_that_spent_the_allowance_reports_the_count() {
    assert_eq!(
        paused(ModelRecoveryCause::RateLimited, Attempt::new(10, 10)).label(),
        "⚠ Rate limited · recovery paused after 10 attempts",
    );
    assert_eq!(
        paused(ModelRecoveryCause::SystemResumed, Attempt::new(10, 10)).label(),
        "⚠ Mac woke from sleep · recovery paused after 10 attempts",
    );
    assert_eq!(
        paused(ModelRecoveryCause::NetworkInterrupted, Attempt::new(10, 10)).label(),
        "⚠ Network interrupted · recovery paused after 10 attempts",
    );
    assert_eq!(
        paused(ModelRecoveryCause::ResponseInterrupted, Attempt::new(10, 10)).label(),
        "⚠ Response ended early · recovery paused after 10 attempts",
    );
    assert_eq!(
        paused(ModelRecoveryCause::ProviderUnavailable, Attempt::new(2, 10)).label(),
        "⚠ Provider unavailable · recovery paused after 2 attempts",
    );
}

#[test]
fn an_expired_credential_is_not_described_as_a_refreshed_one() {
    assert_eq!(
        paused(ModelRecoveryCause::Authentication, Attempt::new(10, 10)).label(),
        "⚠ Authentication expired · recovery paused after 10 attempts",
    );
    let refreshed = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(RetryProgress {
        attempt: Attempt::new(1, 10),
        cause: ModelRecoveryCause::Authentication,
        action: ModelRecoveryAction::RetryingRequest,
        delay: Duration::ZERO,
        deadline: None,
        diagnostic: None,
    }));
    assert_eq!(refreshed.label(), "⚠ Authentication refreshed · retrying request",);
}

#[test]
fn the_request_limit_reports_the_ceiling_rather_than_a_pause() {
    assert_eq!(
        paused(ModelRecoveryCause::RequestLimitReached, Attempt::new(6, 6)).label(),
        "⚠ Response paused · 6/6 provider-request safety limit reached",
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt: Attempt::new(2, 6),
            cause: ModelRecoveryCause::RequestLimitReached,
            action: None,
            diagnostic: Some(ModelFailureDiagnostic::new("ProviderRequestLimitReached")),
        }))
        .label(),
        "⚠ Response paused · ProviderRequestLimitReached · 2/6 provider-request safety limit reached",
    );
}

#[test]
fn the_defaults_stand_in_for_the_references_absent_cause_and_action() {
    assert_eq!(ModelRecoveryCause::default(), ModelRecoveryCause::ProviderUnavailable,);
    assert_eq!(ModelRecoveryAction::default(), ModelRecoveryAction::RetryingRequest,);
    assert_eq!(
        ModelRecoveryRequiredAction::default(),
        ModelRecoveryRequiredAction::None,
    );
}

#[test]
fn every_kind_has_a_tone_and_only_the_recovered_ones_read_as_success() {
    assert_eq!(retry(0, None).tone(), RouteRecoveryStatusTone::Warning);
    assert!(!retry(0, None).is_recovered());
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ManualRetryWithoutFast { diagnostic: None }).tone(),
        RouteRecoveryStatusTone::Warning,
    );

    let recovered = RouteRecoveryStatus::new(RouteRecoveryKind::AutoRecovered {
        attempt: Attempt::new(1, 10),
    });
    assert_eq!(recovered.tone(), RouteRecoveryStatusTone::Success);
    assert!(recovered.is_recovered());
    assert!(RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast).is_recovered());

    assert_eq!(
        paused(ModelRecoveryCause::ProviderUnavailable, Attempt::new(1, 1)).tone(),
        RouteRecoveryStatusTone::Danger,
    );
    assert_eq!(
        RouteRecoveryStatus::new(RouteRecoveryKind::ContentFilter { diagnostic: None }).tone(),
        RouteRecoveryStatusTone::Danger,
    );
}

#[test]
fn a_long_diagnostic_is_cut_on_a_character_boundary_and_marked() {
    let long = format!("provider_error: {}", "é".repeat(200));
    let diagnostic = ModelFailureDiagnostic::new(&long);

    assert!(diagnostic.as_str().len() <= ModelFailureDiagnostic::MAX_BYTES);
    assert!(diagnostic.as_str().ends_with("..."));
    assert!(diagnostic.as_str().starts_with("provider_error: é"));
}

#[test]
fn a_diagnostic_that_fits_is_kept_whole() {
    let exact = "x".repeat(ModelFailureDiagnostic::MAX_BYTES);
    assert_eq!(ModelFailureDiagnostic::new(&exact).as_str(), exact);

    let over = "x".repeat(ModelFailureDiagnostic::MAX_BYTES + 1);
    assert_eq!(
        ModelFailureDiagnostic::new(&over).as_str().len(),
        ModelFailureDiagnostic::MAX_BYTES,
    );
}

#[test]
fn every_cause_has_something_to_say_when_the_provider_does_not() {
    for cause in [
        ModelRecoveryCause::NetworkInterrupted,
        ModelRecoveryCause::ResponseInterrupted,
        ModelRecoveryCause::ResponseMalformed,
        ModelRecoveryCause::ProviderUnavailable,
        ModelRecoveryCause::RateLimited,
        ModelRecoveryCause::SystemResumed,
        ModelRecoveryCause::Authentication,
        ModelRecoveryCause::RequestLimitReached,
    ] {
        let diagnostic = ModelFailureDiagnostic::for_cause(cause);
        assert!(!diagnostic.as_str().is_empty());
        assert_eq!(
            diagnostic.as_str(),
            ModelFailureDiagnostic::default_text_for_cause(cause),
        );
    }
    assert_eq!(
        ModelFailureDiagnostic::default_text_for_cause(ModelRecoveryCause::RateLimited),
        "HTTP 429",
    );
}

#[test]
fn a_status_survives_a_round_trip_through_json() {
    let status = RouteRecoveryStatus::requiring(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt: Attempt::new(3, 10),
            cause: ModelRecoveryCause::RateLimited,
            action: Some(ModelRecoveryAction::Paused),
            diagnostic: Some(ModelFailureDiagnostic::new("HTTP 429")),
        }),
        ModelRecoveryRequiredAction::ContinueLater,
    );

    let encoded = serde_json::to_string(&status).expect("a status encodes");
    let decoded: RouteRecoveryStatus = serde_json::from_str(&encoded).expect("a status decodes");

    assert_eq!(decoded, status);
    assert_eq!(decoded.label(), status.label());
}
