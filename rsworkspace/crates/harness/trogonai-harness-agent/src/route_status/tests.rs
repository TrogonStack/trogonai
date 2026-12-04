use std::time::Duration;

use trogonai_harness_types::{RouteRecoveryStatusTone, ToolCall, ToolCallId, ToolName};

use super::*;
use crate::recovery::{AttemptState, Delivery, Evidence, decide};

fn decision(strategy: Strategy, delay: Duration) -> Decision {
    let mut decision = decide(Evidence::new(
        FailureCause::TransportInterrupted,
        Delivery::DefinitelyUnsent,
        AttemptState::new(1),
    ));
    decision.strategy = strategy;
    decision.delay = delay;
    decision
}

#[test]
fn a_retry_line_names_what_failed_and_what_is_next() {
    let status = auto_retry(
        Attempt::new(2, 10),
        FailureCause::ProviderUnavailable,
        decision(Strategy::RetryRequest, Duration::from_secs(4)),
        Some(ModelFailureDiagnostic::new("upstream said no")),
    );
    assert_eq!(
        status.label(),
        "⚠ Provider unavailable · upstream said no · retrying request in 4s"
    );
    assert_eq!(status.tone(), RouteRecoveryStatusTone::Warning);
    assert_eq!(status.required_action, ModelRecoveryRequiredAction::None);
}

#[test]
fn a_refused_response_retried_reads_as_a_provider_that_would_not_answer() {
    let status = auto_retry(
        Attempt::new(1, 10),
        FailureCause::ContentFilter,
        decision(Strategy::RetryRequest, Duration::ZERO),
        None,
    );
    assert_eq!(status.label(), "⚠ Provider unavailable · retrying request");
}

#[test]
fn a_retry_line_for_a_strategy_that_stopped_still_reads_as_a_retry() {
    let status = auto_retry(
        Attempt::new(1, 10),
        FailureCause::TransportInterrupted,
        decision(Strategy::Stop, Duration::ZERO),
        None,
    );
    assert_eq!(status.label(), "⚠ Network interrupted · retrying request");
}

#[test]
fn a_paused_strategy_is_the_one_stop_that_says_so() {
    let status = auto_retry(
        Attempt::new(1, 10),
        FailureCause::TransportInterrupted,
        decision(Strategy::Pause, Duration::ZERO),
        None,
    );
    assert_eq!(status.label(), "⚠ Network interrupted · recovery paused");
}

#[test]
fn a_turn_that_came_back_says_which_attempt_worked() {
    let status = auto_recovered(Attempt::new(3, 10));
    assert_eq!(status.label(), "✓ recovered · attempt 3");
    assert_eq!(status.tone(), RouteRecoveryStatusTone::Success);
    assert!(status.is_recovered());
}

#[test]
fn a_provider_failure_nobody_named_reads_as_an_unavailable_provider() {
    let completion = ProviderCompletion {
        finish_reason: Some(FinishReason::ProviderError),
        ..ProviderCompletion::default()
    };
    let status = terminal_provider_failure(
        Attempt::new(10, 10),
        &completion,
        Some(ModelFailureDiagnostic::new("upstream said no")),
    )
    .expect("a status");
    assert_eq!(
        status.label(),
        "⚠ Provider unavailable · upstream said no · stopped after 10 attempts"
    );
    assert_eq!(status.tone(), RouteRecoveryStatusTone::Danger);
    assert!(matches!(
        &status.kind,
        RouteRecoveryKind::TerminalProviderError(PausedRecovery { action: None, .. })
    ));
}

#[test]
fn a_refused_response_asks_the_person_to_change_it() {
    let completion = ProviderCompletion {
        finish_reason: Some(FinishReason::ContentFilter),
        ..ProviderCompletion::default()
    };
    let status = terminal_provider_failure(Attempt::new(1, 10), &completion, None).expect("a status");
    assert_eq!(status.label(), "⚠ blocked · content filter");
    assert_eq!(status.required_action, ModelRecoveryRequiredAction::ChangeRequest);
}

#[test]
fn a_stream_that_never_said_why_it_stopped_has_no_terminal_line() {
    assert!(terminal_provider_failure(Attempt::new(1, 10), &ProviderCompletion::default(), None).is_none());
}

#[test]
fn a_turn_that_ran_out_of_retries_says_which_attempt_was_the_last() {
    let status = terminal_auto_retry(
        RecoveryLine::Showing,
        Attempt::new(4, 10),
        ModelFailureDiagnostic::new("upstream said no"),
    )
    .expect("a status");
    assert_eq!(
        status.label(),
        "⚠ Provider unavailable · upstream said no · stopped after 4 attempts"
    );
    assert_eq!(status.tone(), RouteRecoveryStatusTone::Danger);
    assert_eq!(status.required_action, ModelRecoveryRequiredAction::None);
}

#[test]
fn a_turn_that_never_showed_a_recovery_line_has_nothing_to_replace() {
    assert!(
        terminal_auto_retry(
            RecoveryLine::Absent,
            Attempt::new(4, 10),
            ModelFailureDiagnostic::new("upstream said no"),
        )
        .is_none()
    );
}

#[test]
fn a_paused_recovery_asks_for_what_the_evidence_needs() {
    let status = recovery_paused(
        Attempt::new(4, 10),
        FailureCause::RateLimited,
        ModelRecoveryRequiredAction::ContinueLater,
        None,
    );
    assert_eq!(
        status.label(),
        "⚠ Rate limited · HTTP 429 · server requested a longer wait · recovery paused · attempt 4"
    );
    assert_eq!(status.required_action, ModelRecoveryRequiredAction::ContinueLater);
    assert!(matches!(
        &status.kind,
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            action: Some(ModelRecoveryAction::Paused),
            ..
        })
    ));
}

#[test]
fn a_pause_with_nothing_from_the_provider_still_says_something() {
    let status = recovery_paused(
        Attempt::new(10, 10),
        FailureCause::TransportInterrupted,
        ModelRecoveryRequiredAction::ContinueLater,
        None,
    );
    assert_eq!(
        status.label(),
        "⚠ Network interrupted · NetworkInterrupted · recovery paused after 10 attempts"
    );
}

#[test]
fn a_refusal_is_diagnosed_by_the_name_the_contract_gives_it() {
    assert_eq!(
        default_recovery_diagnostic_text(FailureCause::ContentFilter),
        "content_filter"
    );
    assert_eq!(
        default_recovery_diagnostic(FailureCause::RateLimited).as_str(),
        "HTTP 429"
    );
}

#[test]
fn a_tool_that_started_is_what_makes_a_replay_unsafe() {
    let started = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };
    assert_eq!(
        unsafe_no_retry_reason(&ProviderCompletion::default(), started),
        RouteRecoveryUnsafeReason::ToolStart
    );

    let with_calls = ProviderCompletion {
        tool_calls: vec![ToolCall::local(
            ToolCallId::new("q-call").expect("a call id"),
            ToolName::new("read_file").expect("a tool name"),
            "{}".to_owned(),
        )],
        ..ProviderCompletion::default()
    };
    assert_eq!(
        unsafe_no_retry_reason(&with_calls, StreamProgress::default()),
        RouteRecoveryUnsafeReason::ToolStart
    );
}

#[test]
fn text_already_shown_is_the_other_reason_a_replay_is_unsafe() {
    assert_eq!(
        unsafe_no_retry_reason(&ProviderCompletion::default(), StreamProgress::default()),
        RouteRecoveryUnsafeReason::AssistantOutput
    );
}

#[test]
fn each_unsafe_reason_says_what_was_kept() {
    assert_eq!(
        unsafe_no_retry(RouteRecoveryUnsafeReason::AssistantOutput, None).label(),
        "⚠ Response interrupted · partial output preserved"
    );
    assert_eq!(
        unsafe_no_retry(RouteRecoveryUnsafeReason::ToolStart, None).label(),
        "⚠ Tool state needs review · context preserved"
    );
}

fn a_terminal_failure() -> TerminalFailure {
    TerminalFailure {
        ending: TerminalEnding::GaveUp,
        transport_diagnosed: true,
        replay_safe: true,
        progress: StreamProgress::default(),
        attempt: Attempt::new(2, 5),
        diagnostic: None,
    }
}

#[test]
fn a_failure_nothing_was_repeated_by_is_reported_as_the_end_of_the_route() {
    let line = terminal_failure_line(&a_terminal_failure()).expect("a line");

    assert!(matches!(line.kind, RouteRecoveryKind::TerminalProviderError(_)));
}

#[test]
fn a_failure_that_would_repeat_what_a_person_saw_says_which_half_stopped_it() {
    let line = terminal_failure_line(&TerminalFailure {
        replay_safe: false,
        progress: StreamProgress {
            text_bytes: 12,
            ..StreamProgress::default()
        },
        ..a_terminal_failure()
    })
    .expect("a line");

    assert!(matches!(
        line.kind,
        RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::AssistantOutput,
            ..
        }
    ));
}

#[test]
fn a_failure_that_would_repeat_a_tool_call_says_so_rather_than_naming_the_text() {
    let line = terminal_failure_line(&TerminalFailure {
        replay_safe: false,
        progress: StreamProgress {
            saw_tool_start: true,
            ..StreamProgress::default()
        },
        ..a_terminal_failure()
    })
    .expect("a line");

    assert!(matches!(
        line.kind,
        RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::ToolStart,
            ..
        }
    ));
}

#[test]
fn a_turn_that_produced_nothing_and_has_nothing_left_ends_on_the_route_line() {
    let line = terminal_failure_line(&TerminalFailure {
        replay_safe: false,
        attempt: Attempt::new(5, 5),
        ..a_terminal_failure()
    })
    .expect("a line");

    assert!(matches!(line.kind, RouteRecoveryKind::TerminalProviderError(_)));
}

#[test]
fn a_turn_with_attempts_left_that_produced_a_provider_tool_call_is_not_called_exhausted() {
    let line = terminal_failure_line(&TerminalFailure {
        replay_safe: false,
        attempt: Attempt::new(5, 5),
        progress: StreamProgress {
            saw_provider_tool_start: true,
            ..StreamProgress::default()
        },
        ..a_terminal_failure()
    })
    .expect("a line");

    assert!(matches!(line.kind, RouteRecoveryKind::Unsafe { .. }));
}

#[test]
fn a_first_attempt_the_transport_could_not_diagnose_says_nothing() {
    assert!(
        terminal_failure_line(&TerminalFailure {
            transport_diagnosed: false,
            attempt: Attempt::new(1, 5),
            ..a_terminal_failure()
        })
        .is_none()
    );
}

#[test]
fn a_first_attempt_the_transport_could_not_diagnose_still_reports_what_the_provider_said() {
    let line = terminal_failure_line(&TerminalFailure {
        transport_diagnosed: false,
        attempt: Attempt::new(1, 5),
        diagnostic: Some(ModelFailureDiagnostic::new(
            "malformed: chat completions provider error: something went wrong",
        )),
        ..a_terminal_failure()
    })
    .expect("a line");

    let RouteRecoveryKind::TerminalProviderError(paused) = &line.kind else {
        panic!("expected a terminal provider error, got {:?}", line.kind);
    };
    assert!(
        paused
            .diagnostic
            .as_ref()
            .is_some_and(|said| said.as_str().contains("something went wrong")),
        "{paused:?}"
    );
    assert!(line.label().contains("something went wrong"), "{}", line.label());
}

#[test]
fn a_retry_that_ran_out_names_what_was_retried() {
    let line = terminal_failure_line(&TerminalFailure {
        ending: TerminalEnding::Exhausted(FailureCause::ResponseMalformed),
        transport_diagnosed: false,
        replay_safe: false,
        ..a_terminal_failure()
    })
    .expect("a line");
    assert!(line.label().contains("Malformed response"), "{}", line.label());
}

#[test]
fn a_later_attempt_the_transport_could_not_diagnose_reports_the_retrying_ending() {
    let line = terminal_failure_line(&TerminalFailure {
        transport_diagnosed: false,
        replay_safe: false,
        ..a_terminal_failure()
    })
    .expect("a line");

    assert!(matches!(line.kind, RouteRecoveryKind::TerminalProviderError(_)));
}

fn a_failed_answer(finish: FinishReason, content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(Into::into),
        finish_reason: Some(finish),
        ..ProviderCompletion::default()
    }
}

fn a_provider_failure_input() -> ProviderFailureInput {
    ProviderFailureInput {
        progress: StreamProgress::default(),
        attempt: Attempt::new(2, 5),
    }
}

#[test]
fn a_provider_that_broke_before_it_said_anything_ends_on_the_route_line() {
    let failure = ProviderFailure::of(
        &a_failed_answer(FinishReason::ProviderError, None),
        None,
        a_provider_failure_input(),
    )
    .expect("a failed answer");

    assert!(failure.replay_safe());
    assert!(matches!(
        failure.line().kind,
        RouteRecoveryKind::TerminalProviderError(_)
    ));
    assert_eq!(failure.outcome(), PromptOutcome::ProviderError);
    assert!(!failure.consults_route_recovery());
}

#[test]
fn a_provider_that_broke_partway_through_says_which_half_stopped_it() {
    let failure = ProviderFailure::of(
        &a_failed_answer(FinishReason::ProviderError, Some("half an ans")),
        None,
        a_provider_failure_input(),
    )
    .expect("a failed answer");

    assert!(!failure.replay_safe());
    assert!(matches!(
        failure.line().kind,
        RouteRecoveryKind::Unsafe {
            reason: RouteRecoveryUnsafeReason::AssistantOutput,
            ..
        }
    ));
}

#[test]
fn a_provider_that_refused_to_write_is_worth_asking_the_route_about() {
    let failure = ProviderFailure::of(
        &a_failed_answer(FinishReason::ContentFilter, Some("half an ans")),
        None,
        a_provider_failure_input(),
    )
    .expect("a failed answer");

    assert!(failure.consults_route_recovery());
    assert_eq!(failure.outcome(), PromptOutcome::ContentFilter);
    assert!(matches!(failure.line().kind, RouteRecoveryKind::ContentFilter { .. }));
}

#[test]
fn a_failure_the_recovery_pass_already_described_is_not_described_twice() {
    let failure = ProviderFailure::of(
        &a_failed_answer(FinishReason::ProviderError, None),
        Some(ModelFailureDiagnostic::new("upstream said no")),
        a_provider_failure_input(),
    )
    .expect("a failed answer");

    assert_eq!(failure.diagnostic().as_str(), "upstream said no");
}

#[test]
fn a_failure_nobody_described_falls_back_to_the_reason_the_provider_gave() {
    let failure = ProviderFailure::of(
        &a_failed_answer(FinishReason::ProviderError, None),
        None,
        a_provider_failure_input(),
    )
    .expect("a failed answer");

    assert_eq!(failure.diagnostic().as_str(), "error");
}

#[test]
fn an_answer_the_provider_did_not_fail_leaves_nothing_to_show() {
    assert!(
        ProviderFailure::of(
            &a_failed_answer(FinishReason::Stop, Some("done")),
            None,
            a_provider_failure_input(),
        )
        .is_none()
    );
    assert!(ProviderFailure::of(&ProviderCompletion::default(), None, a_provider_failure_input(),).is_none());
}
