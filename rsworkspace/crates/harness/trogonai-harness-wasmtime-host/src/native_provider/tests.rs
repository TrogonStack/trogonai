//! Unit tests.

use trogonai_harness_types::CredentialSource;

use super::*;
use futures_executor::block_on;
use futures_util::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use trogonai_harness_contracts::provider::{
    Delivery, NetworkFailureCause, ProviderRequest, RequestOptions, StreamProvider, ToolChoice,
};
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::Message;

fn selected() -> SelectedCredential {
    SelectedCredential {
        token: Credential::new("host-secret").expect("credential"),
        source: CredentialSource::TrogonaiLogin,
        account_id: Some("account_123".to_owned()),
        team_id: Some("rust-fixture-team".to_owned()),
        team_slug: Some("renamable-team".to_owned()),
        refresh_after: Some(UnixMillis::new(10)),
    }
}

#[test]
fn resolved_authority_keeps_identity_generation_and_expiry_host_side() {
    let authority = ResolvedAuthority::from_selected(selected(), 7, UnixMillis::new(9)).expect("live authority");
    assert_eq!(authority.account.as_ref().unwrap().as_str(), "account_123");
    assert_eq!(authority.team.as_ref().unwrap().as_str(), "rust-fixture-team");
    assert_eq!(authority.generation, 7);
    assert_eq!(authority.refresh_after, Some(UnixMillis::new(10)));
}

#[test]
fn refresh_due_or_invalid_identity_never_becomes_provider_authority() {
    assert!(ResolvedAuthority::from_selected(selected(), 1, UnixMillis::new(10)).is_err());
    let mut invalid_account = selected();
    invalid_account.account_id = Some("account with spaces".to_owned());
    assert!(ResolvedAuthority::from_selected(invalid_account, 1, UnixMillis::new(0)).is_err());
    let mut invalid_team = selected();
    invalid_team.team_id = Some("team with spaces".to_owned());
    assert!(ResolvedAuthority::from_selected(invalid_team, 1, UnixMillis::new(0)).is_err());
}

/// Sleeps until the test wakes it, so silence is a clock movement rather than a wait.
struct WakeTimer(CancelToken);

#[async_trait::async_trait]
impl Timer for WakeTimer {
    async fn sleep(&self, _: std::time::Duration) {
        self.0.cancelled().await;
    }
}

#[test]
fn a_host_gateway_stream_ends_after_ten_minutes_of_silence() {
    let authority = ResolvedAuthority::from_selected(selected(), 1, UnixMillis::new(0)).expect("live authority");
    let clock = FixedClock::new();
    let wake = CancelToken::new();
    let provider = authority.streaming(
        ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body()),
        Arc::new(clock.clone()),
        Arc::new(WakeTimer(wake.clone())),
        CancelToken::new(),
    );
    let mut events = block_on(provider.stream(ProviderRequest {
        model: ModelId::new("model").expect("model"),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }))
    .expect("the head is accepted");
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(Pin::new(&mut events).poll_next(&mut context).is_pending());
    clock.advance(trogonai_harness_gateway::AGENT_STREAM_STALL_TIMEOUT);
    wake.cancel();
    let polled = Pin::new(&mut events).poll_next(&mut context);
    let Poll::Ready(Some(Err(error))) = polled else {
        panic!("a silent host gateway stream must end once ten minutes pass, got {polled:?}");
    };
    assert!(
        matches!(
            error,
            ProviderError::Transport {
                failure: trogonai_harness_contracts::provider::NetworkFailure {
                    cause: NetworkFailureCause::StreamStalled,
                    delivery: Delivery::PossiblySent,
                },
                ..
            }
        ),
        "the host gateway route reports a stall, got {error:?}"
    );
}
