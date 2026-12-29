use std::num::NonZeroU32;
use std::time::{Duration, SystemTime};

use trogonai_harness_contracts::provider::{Delivery, NetworkFailure, NetworkFailureCause, ProviderError};
use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_gateway::retry::{failure_after_output, settle_missing_model};
use trogonai_harness_gateway::{NetworkCallKind, TracedNetworkCall, error_message};
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};

use super::*;
use crate::attempt_disposition::{FailedAttemptInput, FailedAttemptNext, failed_attempt_next};
use crate::checkpoint::{StreamProgress, is_retryable_model_status};
use crate::context_overflow_retry::{ContextOverflowRetry, OverflowFacts};
use crate::gateway_step::{
    AttemptFailureError, AttemptRecovery, AttemptRecoveryInput, FailedAttemptAccount, RefusedAttempt,
    RefusedAttemptInput,
};
use crate::network_record::failure_kind_from_provider_error;
use crate::recovery::{AttemptState, FailureCause, Progress, RetryPacing, Strategy, ToolEvidence};

#[test]
fn only_transient_provider_failures_may_be_retried() {
    for kind in [
        ProviderStreamFailureKind::RateLimited,
        ProviderStreamFailureKind::ServerError,
        ProviderStreamFailureKind::BadGateway,
        ProviderStreamFailureKind::Unavailable,
        ProviderStreamFailureKind::GatewayTimeout,
    ] {
        assert!(is_retryable_model_failure(kind));
    }
    for kind in [
        ProviderStreamFailureKind::InvalidRequest,
        ProviderStreamFailureKind::Unauthorized,
        ProviderStreamFailureKind::Forbidden,
        ProviderStreamFailureKind::RequestTooLarge,
        ProviderStreamFailureKind::ProviderError,
    ] {
        assert!(!is_retryable_model_failure(kind));
    }
}

#[test]
fn each_failure_kind_maps_to_the_status_the_contract_reports() {
    assert_eq!(
        failure_http_status(ProviderStreamFailureKind::InvalidRequest).code(),
        400
    );
    assert_eq!(failure_http_status(ProviderStreamFailureKind::RateLimited).code(), 429);
    assert_eq!(
        failure_http_status(ProviderStreamFailureKind::ProviderError).code(),
        502
    );
}

#[test]
fn context_overflow_recovery_is_typed_safe_and_bounded() {
    let context_failure = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("AI_APICallError: input exceeds the context window"),
    );
    let unrelated_failure = (ProviderStreamFailureKind::InvalidRequest, Some("invalid tool schema"));
    let grok_prompt_overflow = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("This model's maximum prompt length is 1000000 but the request contains 1003383 tokens."),
    );
    let anthropic_prompt_overflow = (
        ProviderStreamFailureKind::InvalidRequest,
        Some("AI_APICallError: prompt is too long: 1077372 tokens > 1000000 maximum"),
    );
    let request_too_large = (ProviderStreamFailureKind::RequestTooLarge, None);
    let cases = [
        (context_failure, true, true, true, false, true),
        (grok_prompt_overflow, true, true, true, false, true),
        (anthropic_prompt_overflow, true, true, true, false, true),
        (anthropic_prompt_overflow, true, false, true, false, false),
        (request_too_large, true, true, true, false, true),
        (unrelated_failure, true, true, true, false, false),
        (context_failure, false, true, true, false, false),
        (context_failure, true, false, true, false, false),
        (context_failure, true, true, false, false, false),
        (context_failure, true, true, true, true, false),
        (request_too_large, true, false, true, false, false),
    ];
    for (failure, compactable, replay_safe, recovery_available, cancelled, expected) in cases {
        assert_eq!(
            should_recover_context_overflow(
                failure.0,
                failure.1,
                compactable,
                replay_safe,
                recovery_available,
                cancelled
            ),
            expected
        );
    }
}

const OVERSIZED: &str = r#"{"type":"error","error":{"type":"request_too_large","message":"Request exceeds the maximum allowed number of bytes."}}"#;

fn history() -> Vec<HistoryTurn> {
    (0..20)
        .map(|index| {
            let text = format!("{} {index}", "word ".repeat(40));
            HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text.clone()), text)))
        })
        .collect()
}

fn capabilities() -> Capabilities {
    Capabilities::for_model("rust/fixture1").with_context_window(NonZeroU32::new(2_000))
}

fn facts<'a>(history: &'a [HistoryTurn], capabilities: &'a Capabilities) -> OverflowFacts<'a> {
    OverflowFacts {
        history,
        capabilities,
        replay_safe: true,
        cancelled: false,
    }
}

#[test]
fn an_oversized_request_from_a_configured_provider_is_recovered_once() {
    let history = history();
    let capabilities = capabilities();
    for detail in [OVERSIZED.to_owned(), error_message(HttpStatus::new(413), OVERSIZED)] {
        let refusal = ProviderError::BadRequest(detail);
        let mut retry = ContextOverflowRetry::keeping(None);
        assert!(retry.shed_for(&refusal, facts(&history, &capabilities)));
        assert!(!retry.shed_for(&refusal, facts(&history, &capabilities)));
    }
}

#[test]
fn an_oversized_request_after_output_or_cancellation_is_not_sent_again() {
    let history = history();
    let capabilities = capabilities();
    let refusal = ProviderError::BadRequest(OVERSIZED.to_owned());
    let shown = StreamProgress {
        text_bytes: 4,
        attempt_text_bytes: 4,
        ..StreamProgress::default()
    };
    let tool = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };
    for (progress, cancelled) in [(shown, false), (tool, false), (StreamProgress::default(), true)] {
        let mut retry = ContextOverflowRetry::keeping(None);
        assert!(!retry.shed_for(
            &refusal,
            OverflowFacts {
                replay_safe: progress.is_attempt_replay_safe(),
                cancelled,
                ..facts(&history, &capabilities)
            }
        ));
    }
}

#[test]
fn a_missing_model_is_never_treated_as_an_overflow() {
    let history = history();
    let capabilities = capabilities();
    let body = r#"{"error":{"code":"model_not_found","message":"unknown model; maximum context length unavailable"}}"#;
    let refusal = settle_missing_model(ProviderError::Upstream {
        status: 502,
        message: error_message(HttpStatus::new(502), body),
    });
    assert_eq!(
        failure_kind_from_provider_error(&refusal),
        ProviderStreamFailureKind::InvalidRequest
    );
    assert!(!ContextOverflowRetry::keeping(None).shed_for(&refusal, facts(&history, &capabilities)));
    assert!(RefusedAttempt::of(&refusal, refusal_input(1)).is_none());
}

fn refusal_input(consumed: u32) -> RefusedAttemptInput {
    RefusedAttemptInput {
        attempts: AttemptState::new(consumed).with_limit(3),
        pacing: RetryPacing::Idle,
        progress: StreamProgress::default(),
        tool: ToolEvidence::None,
        cancelled: false,
    }
}

#[test]
fn retryable_kinds_agree_with_the_statuses_the_turn_loop_retries() {
    for status in [400, 401, 403, 404, 413, 422, 429, 500, 501, 502, 503, 504] {
        let error = ProviderError::Upstream {
            status,
            message: String::new(),
        };
        let kind = failure_kind_from_provider_error(&error);
        assert_eq!(
            is_retryable_model_failure(kind),
            is_retryable_model_status(HttpStatus::new(status)),
            "{status}"
        );
        assert_eq!(
            RefusedAttempt::of(&error, refusal_input(1)).is_some(),
            is_retryable_model_failure(kind),
            "{status}"
        );
    }
    assert!(!is_retryable_model_failure(ProviderStreamFailureKind::QuotaExhausted));
}

fn recovery(error: ProviderError, progress: StreamProgress, tool: ToolEvidence, cancelled: bool) -> AttemptRecovery {
    let failure = AttemptFailureError::Provider {
        error,
        metric: Box::new(TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )),
    };
    AttemptRecovery::of(
        &FailedAttemptAccount::of(&failure, 0, FailureCause::ProviderUnavailable),
        AttemptRecoveryInput {
            progress,
            attempts: AttemptState::new(1).with_limit(3),
            pacing: RetryPacing::Idle,
            tool,
            recovering: None,
            cancelled,
            exchange_progress: Progress::Unknown,
            recovery_elapsed: None,
        },
    )
}

fn interrupted(failure: NetworkFailure) -> ProviderError {
    ProviderError::Transport {
        message: "connection lost".to_owned(),
        failure,
    }
}

#[test]
fn an_interruption_before_output_may_retry_and_cancellation_stops_it() {
    let unsent = NetworkFailure {
        cause: NetworkFailureCause::TransportInterrupted,
        delivery: Delivery::DefinitelyUnsent,
    };
    let retry = recovery(
        interrupted(unsent),
        StreamProgress::default(),
        ToolEvidence::None,
        false,
    );
    assert_eq!(retry.decision().strategy, Strategy::RetryRequest);
    let next = |cancelled, delay_completed| {
        failed_attempt_next(FailedAttemptInput {
            recovery: retry,
            tool: ToolEvidence::None,
            pause_requested: false,
            cancelled,
            delay_completed,
        })
    };
    assert_eq!(next(false, true), FailedAttemptNext::Retry);
    assert_eq!(next(true, true), FailedAttemptNext::Interrupted);
    assert_eq!(next(false, false), FailedAttemptNext::Interrupted);
    let stopped = recovery(interrupted(unsent), StreamProgress::default(), ToolEvidence::None, true);
    assert!(!stopped.will_auto_retry());
}

#[test]
fn an_interruption_after_output_or_a_tool_effect_is_not_sent_again_as_new() {
    let claimed = NetworkFailure {
        cause: NetworkFailureCause::ConnectivityLost,
        delivery: Delivery::DefinitelyUnsent,
    };
    let shown = StreamProgress {
        text_bytes: 4,
        attempt_text_bytes: 4,
        ..StreamProgress::default()
    };
    let partial = recovery(
        interrupted(failure_after_output(claimed)),
        shown,
        ToolEvidence::None,
        false,
    );
    assert_eq!(partial.decision().strategy, Strategy::ContinueResponse);
    assert!(!partial.replay_safe());

    let tool = StreamProgress {
        saw_tool_start: true,
        saw_provider_tool_start: true,
        ..StreamProgress::default()
    };
    let uncertain = recovery(
        interrupted(failure_after_output(claimed)),
        tool,
        ToolEvidence::Uncertain,
        false,
    );
    assert_eq!(uncertain.decision().strategy, Strategy::ReconcileTool);
    assert!(!uncertain.replay_safe());
}

#[test]
fn an_unknown_outcome_is_never_sent_again() {
    let unknown = recovery(
        ProviderError::OutcomeUnknown("lost".to_owned()),
        StreamProgress::default(),
        ToolEvidence::None,
        false,
    );
    assert!(!unknown.will_auto_retry());
}
