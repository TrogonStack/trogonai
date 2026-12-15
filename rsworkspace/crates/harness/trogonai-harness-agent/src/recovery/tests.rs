use super::*;

fn interrupted(consumed: u32) -> Evidence {
    Evidence::new(
        FailureCause::TransportInterrupted,
        Delivery::PossiblySent,
        AttemptState::new(consumed),
    )
}

#[test]
fn the_same_failure_is_always_decided_the_same_way() {
    // A resumed prompt replays this decision against a persisted checkpoint.
    // If the answer moved, the resumed turn would not be the interrupted one.
    let evidence = interrupted(1);
    let first = decide(evidence);

    assert_eq!(first, decide(evidence));
    assert_eq!(first.strategy, Strategy::RetryRequest);
    assert!(first.reserve_provider_attempt);
    assert_eq!(first.delay, Duration::from_millis(250));
}

#[test]
fn what_already_arrived_decides_between_asking_again_and_carrying_on() {
    let nothing_arrived = decide(interrupted(1));
    assert_eq!(nothing_arrived.strategy, Strategy::RetryRequest);

    let partial = decide(interrupted(1).with_output(OutputEvidence::Partial));
    assert_eq!(partial.strategy, Strategy::ContinueResponse);
}

#[test]
fn what_is_known_about_a_tool_call_outranks_what_arrived() {
    let partial = interrupted(1).with_output(OutputEvidence::Partial);

    assert_eq!(
        decide(partial.with_tool(ToolEvidence::ProvenUnexecuted)).strategy,
        Strategy::RegenerateTool
    );
    assert_eq!(
        decide(partial.with_tool(ToolEvidence::Confirmed)).strategy,
        Strategy::ContinueAfterConfirmedTool
    );
    assert_eq!(
        decide(partial.with_tool(ToolEvidence::Uncertain)).strategy,
        Strategy::ReconcileTool,
        "a tool that may have run is reconciled, never repeated"
    );
}

#[test]
fn a_request_that_provably_never_left_is_simply_sent_again() {
    // Nothing ran, so no tool evidence can make repeating it unsafe.
    let unsent = Evidence::new(
        FailureCause::TransportInterrupted,
        Delivery::DefinitelyUnsent,
        AttemptState::new(1),
    )
    .with_output(OutputEvidence::Partial)
    .with_tool(ToolEvidence::Uncertain);

    assert_eq!(decide(unsent).strategy, Strategy::RetryRequest);
}

#[test]
fn a_spent_budget_still_retries_because_exhaustion_no_longer_terminates() {
    let exhausted = interrupted(MAX_PROVIDER_ATTEMPTS);

    let retrying = decide(exhausted);
    assert_eq!(retrying.strategy, Strategy::RetryRequest);
    assert!(retrying.reserve_provider_attempt);

    let uncertain = decide(exhausted.with_tool(ToolEvidence::Uncertain));
    assert_eq!(uncertain.strategy, Strategy::ReconcileTool);
}

#[test]
fn an_overspent_budget_has_nothing_left_rather_than_less_than_nothing() {
    let overspent = AttemptState::new(12).with_limit(10);
    assert_eq!(overspent.remaining(), 0);
    assert_eq!(decide(interrupted(0)).strategy, Strategy::RetryRequest);
    assert_eq!(AttemptState::default().remaining(), MAX_PROVIDER_ATTEMPTS);
}

#[test]
fn the_two_refusals_trogonai_cannot_retry_its_way_out_of_stop_the_turn() {
    let filtered = decide(Evidence::new(
        FailureCause::ContentFilter,
        Delivery::PossiblySent,
        AttemptState::new(0),
    ));
    assert_eq!(filtered.strategy, Strategy::Stop);
    assert_eq!(filtered.required_action, RequiredAction::ChangeRequest);
    assert!(!filtered.reserve_provider_attempt);

    let out_of_requests = decide(Evidence::new(
        FailureCause::RequestLimitReached,
        Delivery::PossiblySent,
        AttemptState::new(0),
    ));
    assert_eq!(
        out_of_requests.strategy,
        Strategy::Stop,
        "the provider's own request limit does not recover by retrying within this turn"
    );
    assert_eq!(out_of_requests.required_action, RequiredAction::ContinueLater);
    assert!(!out_of_requests.reserve_provider_attempt);
}

#[test]
fn a_cancelled_turn_stops_whatever_the_evidence_says() {
    let cancelled = Evidence::new(FailureCause::RateLimited, Delivery::PossiblySent, AttemptState::new(3)).cancelled();

    let decision = decide(cancelled);
    assert_eq!(decision.strategy, Strategy::Stop);
    assert_eq!(decision.required_action, RequiredAction::None);
    assert!(!decision.reserve_provider_attempt);
    assert_eq!(decision.delay, Duration::ZERO);
}

#[test]
fn a_wait_the_provider_asked_for_is_honoured_up_to_the_ceiling() {
    let limited = Evidence::new(FailureCause::RateLimited, Delivery::PossiblySent, AttemptState::new(3));

    let inside = decide(limited.with_retry_after(MAX_RETRY_AFTER));
    assert_eq!(inside.strategy, Strategy::RetryRequest);
    assert_eq!(inside.delay, MAX_RETRY_AFTER);

    let over = decide(limited.with_retry_after(MAX_RETRY_AFTER + Duration::from_secs(1)));
    assert_eq!(
        over.delay,
        MAX_RETRY_AFTER + Duration::from_secs(1),
        "a busy provider's wait is believed, not cut short into another refusal"
    );
    assert!(!over.reserve_provider_attempt);

    let longest_retried = decide(limited.with_retry_after(PAUSE_RETRY_AFTER));
    assert_eq!(longest_retried.strategy, Strategy::RetryRequest);
    assert_eq!(longest_retried.delay, PAUSE_RETRY_AFTER);
    assert!(!longest_retried.reserve_provider_attempt);
}

/// Waits out rate limits answering `hint` each time until the policy pauses,
/// and answers how many it retried through and how long that took.
fn wait_out_rate_limits(hint: Option<Duration>) -> (u32, Duration) {
    let mut pacing = RetryPacing::Idle;
    let mut waited = Duration::ZERO;
    for refusal in 0..1_000 {
        let mut evidence =
            Evidence::new(FailureCause::RateLimited, Delivery::PossiblySent, AttemptState::new(9)).with_pacing(pacing);
        if let Some(hint) = hint {
            evidence = evidence.with_retry_after(hint);
        }
        let decision = decide(evidence);
        if decision.strategy == Strategy::Pause {
            assert_eq!(decision.required_action, RequiredAction::ContinueLater, "{hint:?}");
            assert!(!decision.auto_recovers(), "{hint:?}");
            return (refusal, waited);
        }
        assert_eq!(decision.strategy, Strategy::RetryRequest, "{hint:?} refusal {refusal}");
        assert!(decision.auto_recovers(), "{hint:?} refusal {refusal}");
        assert!(
            !decision.reserve_provider_attempt,
            "a refused request is not one of the prompt's requests: {hint:?} refusal {refusal}"
        );
        waited += decision.delay;
        pacing = decision.next_pacing;
    }
    panic!("{hint:?}: a run of rate limits never paused");
}

#[test]
fn a_run_of_rate_limits_spends_no_requests_and_pauses_at_the_wait_limit() {
    for hint in [None, Some(Duration::from_secs(1))] {
        let (retried, waited) = wait_out_rate_limits(hint);
        assert!(waited <= MAX_RATE_LIMIT_WAIT, "{hint:?} waited {waited:?}");
        assert!(
            waited >= Duration::from_secs(9 * 60),
            "a short hint does not hurry the backoff: {hint:?} waited {waited:?}"
        );
        assert!(retried >= 20, "{hint:?} paused after {retried}");
    }
}

#[test]
fn a_provider_asking_for_nearly_the_pause_threshold_each_time_is_held_to_the_wait_limit() {
    let (retried, waited) = wait_out_rate_limits(Some(PAUSE_RETRY_AFTER - Duration::from_secs(1)));
    assert_eq!(
        retried, 2,
        "two near-threshold waits fit the limit and a third does not"
    );
    assert!(waited <= MAX_RATE_LIMIT_WAIT, "waited {waited:?}");
}

#[test]
fn only_rate_limits_in_a_row_count_toward_the_pause() {
    let after_other_failures = Evidence::new(FailureCause::RateLimited, Delivery::PossiblySent, AttemptState::new(1))
        .with_pacing(RetryPacing::Implicit {
            cause: FailureCause::ProviderUnavailable,
            attempt: 20,
            waited: MAX_RATE_LIMIT_WAIT,
        });
    let decision = decide(after_other_failures);
    assert_eq!(decision.strategy, Strategy::RetryRequest);
    assert_eq!(decision.next_pacing.attempt_number(), 1);
    assert_eq!(decision.next_pacing.waited(), decision.delay);
}

#[test]
fn a_rate_limit_asking_for_hours_pauses_for_continue_later() {
    let limited = Evidence::new(FailureCause::RateLimited, Delivery::PossiblySent, AttemptState::new(1));
    for asked_for in [
        PAUSE_RETRY_AFTER + Duration::from_secs(1),
        Duration::from_secs(14 * 60 * 60),
        Duration::from_secs(u64::MAX),
    ] {
        let decision = decide(limited.with_retry_after(asked_for));
        assert_eq!(decision.strategy, Strategy::Pause, "{asked_for:?}");
        assert_eq!(decision.required_action, RequiredAction::ContinueLater);
        assert!(
            !decision.reserve_provider_attempt,
            "a pause spends none of the prompt's requests"
        );
        assert_eq!(decision.delay, Duration::ZERO);
    }
}

#[test]
fn a_long_wait_only_pauses_a_rate_limit() {
    let unavailable = Evidence::new(
        FailureCause::ProviderUnavailable,
        Delivery::PossiblySent,
        AttemptState::new(1),
    );
    let decision = decide(unavailable.with_retry_after(Duration::from_secs(14 * 60 * 60)));
    assert_ne!(decision.strategy, Strategy::Pause);
    assert_eq!(decision.delay, MAX_RETRY_AFTER);
}

#[test]
fn the_retry_schedule_climbs_to_the_ceiling_and_stays_there() {
    let expected = [
        Duration::from_millis(250),
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
        Duration::from_secs(16),
        Duration::from_secs(30),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ];

    let mut total = Duration::ZERO;
    for (index, delay) in expected.iter().enumerate() {
        let attempt = u32::try_from(index + 1).expect("nine attempts fit");
        assert_eq!(retry_delay(attempt), *delay, "attempt {attempt}");
        total += *delay;
    }

    assert_eq!(
        total,
        Duration::from_millis(121_250),
        "the whole budget spent on waiting is about two minutes"
    );
    assert_eq!(retry_delay(0), Duration::ZERO);
    assert_eq!(retry_delay(u32::MAX), MAX_RETRY_AFTER);
}

#[test]
fn backing_off_is_paced_apart_from_the_request_budget() {
    // The pacing counts consecutive failures, not requests: a prompt near
    // the end of its budget still starts a fresh run of failures at 250 ms.
    let first = decide(interrupted(6));
    assert_eq!(first.delay, Duration::from_millis(250));

    let second = decide(interrupted(7).with_pacing(first.next_pacing));
    assert_eq!(second.delay, Duration::from_secs(1));

    let other_cause = decide(
        Evidence::new(
            FailureCause::ProviderUnavailable,
            Delivery::PossiblySent,
            AttemptState::new(8),
        )
        .with_pacing(second.next_pacing),
    );
    assert_eq!(
        other_cause.delay,
        Duration::from_millis(250),
        "a different failure is a different run, and starts over"
    );
}

#[test]
fn a_zero_server_hint_keeps_implicit_pacing_instead_of_flooding() {
    let first_provider = decide(Evidence::new(
        FailureCause::ProviderUnavailable,
        Delivery::PossiblySent,
        AttemptState::new(8),
    ));
    assert!(matches!(
        first_provider.next_pacing,
        RetryPacing::Implicit { attempt: 1, .. }
    ));

    let zero_hinted = decide(
        Evidence::new(
            FailureCause::ProviderUnavailable,
            Delivery::PossiblySent,
            AttemptState::new(9),
        )
        .with_pacing(first_provider.next_pacing)
        .with_retry_after(Duration::ZERO),
    );

    assert_eq!(zero_hinted.delay, Duration::from_secs(1));
    assert!(matches!(zero_hinted.next_pacing, RetryPacing::Implicit { .. }));

    let zero_hinted_again = decide(
        Evidence::new(
            FailureCause::ProviderUnavailable,
            Delivery::PossiblySent,
            AttemptState::new(10),
        )
        .with_pacing(zero_hinted.next_pacing)
        .with_retry_after(Duration::ZERO),
    );
    assert_eq!(zero_hinted_again.delay, Duration::from_secs(2));

    let explicitly_timed = decide(
        Evidence::new(
            FailureCause::ProviderUnavailable,
            Delivery::PossiblySent,
            AttemptState::new(11),
        )
        .with_pacing(zero_hinted_again.next_pacing)
        .with_retry_after(Duration::from_secs(4)),
    );
    assert_eq!(explicitly_timed.delay, Duration::from_secs(4));
    assert_eq!(explicitly_timed.next_pacing, RetryPacing::Idle);
}

#[test]
fn a_machine_that_woke_up_is_recovered_from_like_any_interruption() {
    let resumed = Evidence::new(
        FailureCause::SystemResumed,
        Delivery::DefinitelyUnsent,
        AttemptState::new(4),
    );

    let retrying = decide(resumed);
    assert_eq!(retrying.strategy, Strategy::RetryRequest);
    assert_eq!(retrying.delay, Duration::from_millis(250));
    assert!(retrying.reserve_provider_attempt);

    let continuing = decide(
        Evidence::new(
            FailureCause::SystemResumed,
            Delivery::PossiblySent,
            AttemptState::new(4),
        )
        .with_output(OutputEvidence::Partial),
    );
    assert_eq!(continuing.strategy, Strategy::ContinueResponse);
    assert!(continuing.reserve_provider_attempt);

    let spent = Evidence::new(
        FailureCause::SystemResumed,
        Delivery::PossiblySent,
        AttemptState::new(MAX_PROVIDER_ATTEMPTS),
    )
    .with_output(OutputEvidence::Partial);
    assert_eq!(decide(spent).strategy, Strategy::ContinueResponse);
    assert!(decide(spent).reserve_provider_attempt);
}

#[test]
fn connectivity_loss_waits_without_consuming_the_attempt_budget() {
    let waiting = decide(Evidence::new(
        FailureCause::ConnectivityLost,
        Delivery::DefinitelyUnsent,
        AttemptState::new(3),
    ));
    assert_eq!(waiting.strategy, Strategy::WaitForConnectivity);
    assert!(!waiting.reserve_provider_attempt);
    assert_eq!(waiting.delay, Duration::from_secs(1));

    let waiting_again = decide(
        Evidence::new(
            FailureCause::ConnectivityLost,
            Delivery::DefinitelyUnsent,
            AttemptState::new(4),
        )
        .with_pacing(waiting.next_pacing),
    );
    assert_eq!(waiting_again.delay, Duration::from_secs(2));

    let still_waiting = decide(Evidence::new(
        FailureCause::ConnectivityLost,
        Delivery::PossiblySent,
        AttemptState::new(10),
    ));
    assert_eq!(still_waiting.strategy, Strategy::WaitForConnectivity);
}

#[test]
fn stream_timeout_probes_liveness_instead_of_pausing() {
    let probing = decide(Evidence::new(
        FailureCause::ProviderStreamTimeout,
        Delivery::PossiblySent,
        AttemptState::new(1),
    ));
    assert_eq!(probing.strategy, Strategy::ProbeLiveness);
    assert_eq!(probing.required_action, RequiredAction::None);
    assert!(!probing.reserve_provider_attempt);
    assert_eq!(probing.delay, Duration::from_millis(250));

    let uncertain_tool = decide(
        Evidence::new(
            FailureCause::ProviderStreamTimeout,
            Delivery::PossiblySent,
            AttemptState::new(1),
        )
        .with_tool(ToolEvidence::Uncertain),
    );
    assert_eq!(uncertain_tool.strategy, Strategy::ProbeLiveness);
    assert_eq!(uncertain_tool.required_action, RequiredAction::InspectUncertainTool);
}

#[test]
fn stalled_progress_stops_instead_of_restarting_forever() {
    let stalled = decide(
        Evidence::new(
            FailureCause::ConnectivityLost,
            Delivery::DefinitelyUnsent,
            AttemptState::new(4),
        )
        .with_progress(Progress::Stalled),
    );
    assert_eq!(stalled.strategy, Strategy::Stop);
    assert_eq!(stalled.required_action, RequiredAction::SurfaceStall);

    let budgeted = decide(
        Evidence::new(
            FailureCause::ResponseInterrupted,
            Delivery::PossiblySent,
            AttemptState::new(4),
        )
        .with_progress(Progress::Stalled),
    );
    assert_eq!(budgeted.strategy, Strategy::RetryRequest);
    assert!(budgeted.reserve_provider_attempt);

    let advancing = decide(
        Evidence::new(
            FailureCause::ResponseInterrupted,
            Delivery::PossiblySent,
            AttemptState::new(4),
        )
        .with_progress(Progress::Advancing),
    );
    assert_eq!(advancing.strategy, Strategy::RetryRequest);
}

#[test]
fn a_malformed_answer_is_asked_again_only_a_few_times_in_a_row() {
    let mut pacing = RetryPacing::Idle;
    for _ in 0..MAX_MALFORMED_RETRIES {
        let decision = decide(
            Evidence::new(
                FailureCause::ResponseMalformed,
                Delivery::PossiblySent,
                AttemptState::new(1),
            )
            .with_pacing(pacing),
        );
        assert_eq!(decision.strategy, Strategy::RetryRequest);
        assert!(decision.reserve_provider_attempt, "each one spends the turn's requests");
        pacing = decision.next_pacing;
    }
    let stopped = decide(
        Evidence::new(
            FailureCause::ResponseMalformed,
            Delivery::PossiblySent,
            AttemptState::new(1),
        )
        .with_pacing(pacing),
    );
    assert_eq!(stopped, Decision::stopping());
}

#[test]
fn billable_retries_throttle_past_the_recovery_window_without_dying() {
    let base = Evidence::new(
        FailureCause::ProviderUnavailable,
        Delivery::PossiblySent,
        AttemptState::new(8),
    );
    assert!(!decide(base).throttled);

    let throttled = decide(base.with_recovery_elapsed(BILLABLE_RETRY_WINDOW + Duration::from_nanos(1)));
    assert!(throttled.throttled);
    assert_eq!(throttled.delay, THROTTLED_RETRY_DELAY);
    assert_eq!(throttled.strategy, Strategy::RetryRequest);

    let hinted = decide(
        base.with_recovery_elapsed(BILLABLE_RETRY_WINDOW + Duration::from_nanos(1))
            .with_retry_after(Duration::from_secs(1)),
    );
    assert!(hinted.throttled);
    assert_eq!(hinted.delay, THROTTLED_RETRY_DELAY);
}

#[test]
fn giving_up_the_fast_route_is_limited_to_replayable_provider_outages() {
    assert!(should_disable_fast_route(true, FailureCause::ProviderUnavailable, true));
    assert!(!should_disable_fast_route(
        false,
        FailureCause::ProviderUnavailable,
        true
    ));
    assert!(
        !should_disable_fast_route(true, FailureCause::ProviderUnavailable, false),
        "a request that may already have run is not moved to another route"
    );
    assert!(!should_disable_fast_route(true, FailureCause::RateLimited, true));
    assert!(!should_disable_fast_route(
        true,
        FailureCause::TransportInterrupted,
        true
    ));
}

#[test]
fn a_continuation_overlaps_only_where_the_bytes_repeat_exactly() {
    let cases: [(&[u8], &[u8], usize); 7] = [
        (b"", b"next", 0),
        (b"hello", b" world", 0),
        (b"hello world", b"world again", 5),
        (b"abcabc", b"abcX", 3),
        (b"same", b"same", 4),
        ("café".as_bytes(), "é noir".as_bytes(), 2),
        (b"almost", b"Almost", 0),
    ];

    for (existing, incoming, expected) in cases {
        assert_eq!(
            exact_continuation_overlap(existing, incoming),
            expected,
            "{} then {}",
            String::from_utf8_lossy(existing),
            String::from_utf8_lossy(incoming)
        );
    }
}

#[test]
fn a_long_run_of_one_byte_is_still_answered_exactly() {
    // The input that makes a naive search quadratic, and the one a model
    // producing a table or a rule of dashes actually sends.
    let boundary = 32 * 1024;
    let mut existing = vec![b'a'; boundary];
    let incoming = vec![b'a'; boundary];
    *existing.last_mut().expect("not empty") = b'b';

    assert_eq!(exact_continuation_overlap(&existing, &incoming), 0);
}

#[test]
fn a_probe_never_spends_more_comparisons_than_it_was_given() {
    let boundary = 4096;
    let mut existing = vec![b'a'; boundary];
    let incoming = vec![b'a'; boundary - 1];
    *existing.last_mut().expect("not empty") = b'b';

    let possible = probe_continuation_extension(&existing, &incoming, incoming.len());
    assert_eq!(possible.outcome, ContinuationProbeOutcome::MayExtend);
    assert_eq!(possible.comparisons, incoming.len());

    let exhausted = probe_continuation_extension(&existing, &incoming, 1);
    assert_eq!(exhausted.outcome, ContinuationProbeOutcome::BudgetExhausted);
    assert_eq!(exhausted.comparisons, 1);
}

#[test]
fn nothing_shorter_than_what_arrived_can_be_extended_into() {
    let probe = probe_continuation_extension(b"abc", b"abcd", 100);
    assert_eq!(probe.outcome, ContinuationProbeOutcome::CannotExtend);
    assert_eq!(
        probe.comparisons, 0,
        "the answer is in the lengths, so no bytes are read"
    );

    let exact = probe_continuation_extension(b"abc", b"abc", 100);
    assert_eq!(exact.outcome, ContinuationProbeOutcome::CannotExtend);

    let no_match = probe_continuation_extension(b"abcdef", b"xy", 100);
    assert_eq!(no_match.outcome, ContinuationProbeOutcome::CannotExtend);
    assert!(no_match.comparisons > 0);
}
