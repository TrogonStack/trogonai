use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_auth::{CredentialError, OAuthError};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};

use super::*;

fn credential(raw: &str) -> Credential {
    Credential::new(raw).expect("a non-empty credential")
}

enum Answer {
    Renewed(&'static str),
    Nothing,
    Failed,
}

struct Renewal {
    answer: Answer,
    asked: AtomicUsize,
}

impl Renewal {
    fn answering(answer: Answer) -> Self {
        Self {
            answer,
            asked: AtomicUsize::new(0),
        }
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait(?Send)]
impl GatewayCredentialRefresher for Renewal {
    async fn refresh(
        &self,
        _source: CredentialSource,
        _mode: CredentialRefreshMode,
    ) -> Result<Option<Credential>, CredentialError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        match self.answer {
            Answer::Renewed(raw) => Ok(Some(credential(raw))),
            Answer::Nothing => Ok(None),
            Answer::Failed => Err(CredentialError::OAuth(OAuthError::InvalidResponse)),
        }
    }
}

fn gateway_tracer() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some(GATEWAY_TRACE_SCOPE)))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn signed_in(active: &Credential) -> RunningCredential<'_> {
    RunningCredential {
        source: Some(CredentialSource::TrogonaiLogin),
        active,
    }
}

#[test]
fn a_turn_that_never_recorded_a_source_keeps_the_credential_it_has() {
    let active = credential("live");
    let renewal = Renewal::answering(Answer::Renewed("fresh"));
    let (tracer, sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        Some(&renewal),
        RunningCredential {
            source: None,
            active: &active,
        },
        CredentialRefreshMode::Force,
        &tracer,
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert_eq!(renewal.asked(), 0);
    assert!(sink.written().is_empty());
}

#[test]
fn a_source_renewing_cannot_change_is_not_asked_about() {
    let active = credential("live");
    let renewal = Renewal::answering(Answer::Renewed("fresh"));
    let (tracer, _sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        Some(&renewal),
        RunningCredential {
            source: Some(CredentialSource::StoredKey),
            active: &active,
        },
        CredentialRefreshMode::Force,
        &tracer,
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert_eq!(renewal.asked(), 0);
}

#[test]
fn a_host_with_nothing_to_renew_with_leaves_the_turn_as_it_is() {
    let active = credential("live");
    let (tracer, sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        None,
        signed_in(&active),
        CredentialRefreshMode::IfNeeded,
        &tracer,
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert!(sink.written().is_empty());
}

#[test]
fn a_renewal_that_came_back_with_nothing_is_not_a_renewal() {
    let active = credential("live");
    let renewal = Renewal::answering(Answer::Nothing);
    let (tracer, sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        Some(&renewal),
        signed_in(&active),
        CredentialRefreshMode::IfNeeded,
        &tracer,
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert_eq!(renewal.asked(), 1);
    assert!(sink.written().is_empty());
}

#[test]
fn a_renewal_that_failed_says_so_and_the_turn_carries_on() {
    let active = credential("live");
    let renewal = Renewal::answering(Answer::Failed);
    let (tracer, sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        Some(&renewal),
        signed_in(&active),
        CredentialRefreshMode::Force,
        &tracer,
        TraceContext::default(),
    ));

    assert!(renewed.is_none());
    assert!(
        sink.written()
            .contains("credential_refresh_failed source=trogonai_login mode=force err=InvalidOAuthResponse"),
        "{}",
        sink.written()
    );
}

#[test]
fn a_renewed_credential_is_what_the_rest_of_the_turn_sends() {
    let active = credential("live");
    let renewal = Renewal::answering(Answer::Renewed("fresh"));
    let (tracer, sink) = gateway_tracer();

    let renewed = block_on(renew_running_credential(
        Some(&renewal),
        signed_in(&active),
        CredentialRefreshMode::IfNeeded,
        &tracer,
        TraceContext::default(),
    ))
    .expect("a signed-in session renews");

    assert_eq!(renewed.credential, credential("fresh"));
    assert!(
        sink.written()
            .contains("credential_refreshed source=trogonai_login mode=if_needed"),
        "{}",
        sink.written()
    );
}
