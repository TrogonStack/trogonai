use std::time::Duration;

use futures_util::{StreamExt, stream};
use trogonai_harness_contracts::provider::{Delivery, NetworkFailure, NetworkFailureCause};

use super::*;

fn dropped(delivery: Delivery) -> ProviderError {
    ProviderError::Transport {
        message: "connection reset".to_owned(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery,
        },
    }
}

fn rate_limited() -> ProviderError {
    ProviderError::RateLimited {
        retry_after: Some(Duration::from_secs(1)),
    }
}

fn upstream() -> ProviderError {
    ProviderError::Upstream {
        status: 503,
        message: "down".to_owned(),
    }
}

fn finished(finish_reason: Option<FinishReason>) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        finish_reason,
        ..ProviderCompletion::default()
    }))
}

/// How a guarded stream of `events` ends.
fn last(events: Vec<Result<StreamEvent, ProviderError>>) -> Result<StreamEvent, ProviderError> {
    let guarded = UnknownOutcome::Stop.guard(Box::pin(stream::iter(events)));
    futures_executor::block_on(guarded.collect::<Vec<_>>())
        .pop()
        .expect("the stream had an event")
}

#[test]
fn a_request_that_may_have_been_served_is_not_retryable_under_stop() {
    for error in [dropped(Delivery::PossiblySent), upstream()] {
        let settled = UnknownOutcome::Stop.settle(error);
        assert!(matches!(settled, ProviderError::OutcomeUnknown(_)), "{settled:?}");
        assert!(!settled.is_retryable());
    }
}

#[test]
fn a_request_that_provably_went_unserved_stays_retryable_under_stop() {
    for error in [dropped(Delivery::DefinitelyUnsent), rate_limited()] {
        assert!(UnknownOutcome::Stop.settle(error).is_retryable());
    }
}

#[test]
fn retry_leaves_every_failure_as_the_provider_reported_it() {
    assert!(matches!(
        UnknownOutcome::Retry.settle(dropped(Delivery::PossiblySent)),
        ProviderError::Transport { .. }
    ));
    assert!(matches!(
        UnknownOutcome::Retry.settle(upstream()),
        ProviderError::Upstream { status: 503, .. }
    ));
}

#[test]
fn a_rate_limit_is_a_refusal_only_until_the_answer_starts() {
    let quiet = last(vec![Ok(StreamEvent::Content(String::new())), Err(rate_limited())]);
    assert!(matches!(quiet, Err(ProviderError::RateLimited { .. })), "{quiet:?}");

    for started in [
        StreamEvent::Content("par".to_owned()),
        StreamEvent::Reasoning("hm".to_owned()),
    ] {
        let answered = last(vec![Ok(started), Err(rate_limited())]);
        assert!(
            matches!(answered, Err(ProviderError::OutcomeUnknown(_))),
            "{answered:?}"
        );
    }
}

#[test]
fn an_answer_the_provider_never_settled_is_an_unknown_outcome() {
    for reason in [None, Some(FinishReason::ProviderError)] {
        let ended = last(vec![Ok(finished(reason))]);
        assert!(matches!(ended, Err(ProviderError::OutcomeUnknown(_))), "{ended:?}");
    }
}

#[test]
fn an_answer_the_provider_settled_passes_through() {
    for reason in [FinishReason::Stop, FinishReason::Length, FinishReason::ContentFilter] {
        let ended = last(vec![Ok(finished(Some(reason)))]);
        assert!(matches!(ended, Ok(StreamEvent::Finished(_))), "{ended:?}");
    }
}

#[test]
fn a_stream_that_ends_without_finishing_is_an_unknown_outcome() {
    let ended = last(vec![Ok(StreamEvent::Content("par".to_owned()))]);
    assert!(matches!(ended, Err(ProviderError::OutcomeUnknown(_))), "{ended:?}");
}

#[test]
fn only_a_status_that_turns_the_request_away_is_a_refusal() {
    let settle = |status| UnknownOutcome::Stop.settle_refusal(upstream(), Some(HttpStatus::new(status)));
    for status in [402, 404, 405, 409, 422, 451] {
        let settled = settle(status);
        assert!(matches!(settled, ProviderError::BadRequest(_)), "{status}: {settled:?}");
    }
    for status in [408, 499, 500, 503, 529] {
        let settled = settle(status);
        assert!(
            matches!(settled, ProviderError::OutcomeUnknown(_)),
            "{status}: {settled:?}"
        );
    }
}
