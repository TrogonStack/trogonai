use std::time::SystemTime;

use trogonai_harness_contracts::provider::{Delivery, NetworkFailure, NetworkFailureCause};
use trogonai_harness_gateway::{NetworkCallKind, TracedNetworkCall};

use super::*;

fn provider(error: ProviderError) -> AttemptFailureError {
    AttemptFailureError::Provider {
        error,
        metric: Box::new(TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )),
    }
}

#[test]
fn a_gateway_that_answered_is_read_back_as_what_it_answered() {
    let refusal = HttpRefusal::of(&provider(ProviderError::Upstream {
        status: 503,
        message: "upstream is down".to_owned(),
    }))
    .expect("the gateway answered");
    assert_eq!(refusal.status(), HttpStatus::new(503));
    assert_eq!(refusal.body(), Some("upstream is down"));
    assert_eq!(refusal.retry_after(), None);
    assert!(!refusal.rejected_the_credential());
    assert_eq!(refusal.cause(), FailureCause::ProviderUnavailable);
}

#[test]
fn a_rate_limit_carries_the_wait_the_provider_asked_for() {
    let refusal = HttpRefusal::of(&provider(ProviderError::RateLimited {
        retry_after: Some(Duration::from_secs(12)),
    }))
    .expect("the gateway answered");
    assert_eq!(refusal.status(), HttpStatus::new(429));
    assert_eq!(refusal.retry_after(), Some(Duration::from_secs(12)));
    assert_eq!(refusal.cause(), FailureCause::RateLimited);
    assert!(refusal.worth_asking_again());
}

#[test]
fn a_refused_credential_is_the_one_a_turn_may_re_mint_for() {
    let refusal = HttpRefusal::of(&provider(ProviderError::Unauthorized("token expired".to_owned())))
        .expect("the gateway answered");
    assert!(refusal.rejected_the_credential());
    assert_eq!(refusal.status(), HttpStatus::new(401));
}

#[test]
fn a_request_that_got_no_answer_at_all_is_not_a_refusal() {
    assert_eq!(
        HttpRefusal::of(&provider(ProviderError::Transport {
            message: "connection reset".to_owned(),
            failure: NetworkFailure {
                cause: NetworkFailureCause::TransportInterrupted,
                delivery: Delivery::DefinitelyUnsent,
            },
        })),
        None
    );
    assert_eq!(
        HttpRefusal::of(&provider(ProviderError::Malformed("not json".to_owned()))),
        None
    );
    assert_eq!(HttpRefusal::of(&provider(ProviderError::Cancelled)), None);
    assert_eq!(HttpRefusal::of(&AttemptFailureError::Cancelled), None);
}

#[test]
fn a_bad_request_is_answered_and_not_worth_asking_again() {
    let refusal = HttpRefusal::of(&provider(ProviderError::BadRequest("payload too large".to_owned())))
        .expect("the gateway answered");
    assert_eq!(refusal.status(), HttpStatus::new(400));
    assert!(!refusal.worth_asking_again());
}

#[test]
fn an_answer_that_stopped_short_is_recovered_as_an_interruption() {
    let answer = ProviderCompletion::default();
    let (cause, _) = answer_failure(&answer).expect("nothing finished it");
    assert_eq!(cause, FailureCause::ResponseInterrupted);
}

#[test]
fn a_provider_that_refused_to_write_is_told_apart_from_one_that_broke() {
    let filtered = ProviderCompletion {
        finish_reason: Some(FinishReason::ContentFilter),
        ..ProviderCompletion::default()
    };
    let (cause, _) = answer_failure(&filtered).expect("the provider failed it");
    assert_eq!(cause, FailureCause::ContentFilter);

    let broken = ProviderCompletion {
        finish_reason: Some(FinishReason::ProviderError),
        ..ProviderCompletion::default()
    };
    let (cause, _) = answer_failure(&broken).expect("the provider failed it");
    assert_eq!(cause, FailureCause::ProviderUnavailable);
}

#[test]
fn an_answer_the_provider_stood_behind_has_nothing_to_recover_from() {
    let answered = ProviderCompletion {
        finish_reason: Some(FinishReason::Stop),
        content: Some("done".to_owned()),
        ..ProviderCompletion::default()
    };
    assert!(answer_failure(&answered).is_none());
}

#[test]
fn a_failed_answer_speaks_for_itself_where_it_said_anything() {
    let broken = ProviderCompletion {
        finish_reason: Some(FinishReason::ProviderError),
        provider_failure_detail: Some("upstream_timeout".to_owned()),
        ..ProviderCompletion::default()
    };
    let (_, diagnostic) = answer_failure(&broken).expect("the provider failed it");
    assert_eq!(diagnostic.as_str(), "upstream_timeout");
}

#[test]
fn only_a_provider_managed_catalog_ceiling_can_stay_implicit_after_a_cut() {
    use trogonai_harness_contracts::provider::ResponsesOutputLimit::{Explicit, OmitModelDefault, ProviderWindow};
    for policy in [Explicit, OmitModelDefault] {
        assert_eq!(fit_reply(policy, Some(100), Some(100), 30), Some(30));
    }
    assert_eq!(fit_reply(ProviderWindow, Some(100), Some(100), 30), None);
    assert_eq!(fit_reply(ProviderWindow, Some(100), None, 30), Some(30));
    assert_eq!(fit_reply(ProviderWindow, Some(25), Some(100), 30), Some(25));
    assert_eq!(fit_reply(ProviderWindow, Some(40), Some(100), 30), Some(30));
}
