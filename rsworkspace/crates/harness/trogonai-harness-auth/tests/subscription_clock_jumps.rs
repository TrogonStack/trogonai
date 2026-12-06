//! Subscription expiry follows the token response across host-clock jumps.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_auth::{
    CredentialResolver, Method, OAuthTransport, Request, Response, SecretBytes, SessionStore, SubscriptionSession,
    TransportError,
};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, MapEnvironment, NoSecretStore, PrivateStore};
use trogonai_harness_types::{Credential, Profile, ProviderId, UnixMillis};

const ACCESS_JWT: &str = "e30.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoicnVzdC1hY2N0LTEyMyJ9LCJleHAiOjIwMDAwMDAwMDB9.signature";
const START_SECONDS: u64 = 100;
const TOKEN_DELAY_SECONDS: u64 = 7_200;
const USERINFO_DELAY_SECONDS: u64 = 300;
const TOKEN_LIFETIME_SECONDS: u64 = 3_600;

struct ResumingTransport {
    clock: FixedClock,
    provider: ProviderId,
    token_requests: AtomicUsize,
}

#[async_trait]
impl OAuthTransport for ResumingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        if request.method == Method::Get {
            assert_eq!(self.provider, ProviderId::Grok);
            self.clock.advance(Duration::from_secs(USERINFO_DELAY_SECONDS));
            return Ok(Response::accepted(SecretBytes::from_text(r#"{"sub":"rust-acct-123"}"#)));
        }
        assert_eq!(
            request.method,
            if self.provider == ProviderId::Codex {
                Method::PostJson
            } else {
                Method::PostForm
            }
        );
        self.token_requests.fetch_add(1, Ordering::SeqCst);
        self.clock.advance(Duration::from_secs(TOKEN_DELAY_SECONDS));
        let access = if self.provider == ProviderId::Codex {
            ACCESS_JWT
        } else {
            "fresh-access"
        };
        Ok(Response::accepted(SecretBytes::from_text(&format!(
            r#"{{"access_token":"{access}","refresh_token":"rotated","expires_in":{TOKEN_LIFETIME_SECONDS}}}"#
        ))))
    }
}

fn assert_refresh_uses_response_time(provider: ProviderId, forced: bool) {
    let clock = FixedClock::new();
    clock.advance(Duration::from_secs(START_SECONDS));
    let sessions = SessionStore::new(
        PrivateStore::new(MemoryPrivateDir::new()),
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock.clone())),
    );
    let subscription = if provider == ProviderId::Codex {
        sessions.subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT")
    } else {
        sessions.subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok")
    };
    block_on(async {
        subscription
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&SubscriptionSession {
                access_token: Credential::new("stale").expect("token"),
                refresh_token: Credential::new("refresh").expect("token"),
                expires_at: UnixMillis::new(if forced { 100_000_000 } else { 1 }),
                account_id: "rust-acct-123".to_owned(),
            })
            .await
            .expect("saved");
    });
    let transport = ResumingTransport {
        clock: clock.clone(),
        provider,
        token_requests: AtomicUsize::new(0),
    };
    let env = MapEnvironment::new();
    let resolver = CredentialResolver::new(&sessions, &NoSecretStore, &transport, &env, &clock);
    let cancel = CancelToken::new();
    let credential = block_on(async {
        match (provider, forced) {
            (ProviderId::Codex, false) => resolver.load_chatgpt_credential(&cancel).await,
            (ProviderId::Codex, true) => resolver.refresh_chatgpt_credential(&cancel).await,
            (ProviderId::Grok, false) => resolver.load_grok_credential(&cancel).await,
            (ProviderId::Grok, true) => resolver.refresh_grok_credential(&cancel).await,
            _ => unreachable!("subscription provider"),
        }
    })
    .expect("refresh succeeds")
    .expect("session remains");
    let expected_expiry = UnixMillis::new(
        i64::try_from((START_SECONDS + TOKEN_DELAY_SECONDS + TOKEN_LIFETIME_SECONDS) * 1_000).expect("bounded expiry"),
    );
    assert_eq!(
        block_on(subscription.read()).expect("rewritten").expires_at,
        expected_expiry,
        "expires_in starts when the token response arrives, not before the host-clock jump"
    );
    assert_eq!(
        credential.refresh_after,
        Some(UnixMillis::new(expected_expiry.as_millis() - 60_000))
    );
    let reloaded = block_on(async {
        if provider == ProviderId::Codex {
            resolver.load_chatgpt_credential(&cancel).await
        } else {
            resolver.load_grok_credential(&cancel).await
        }
    })
    .expect("load succeeds")
    .expect("session remains");
    assert_eq!(reloaded.token, credential.token);
    assert_eq!(transport.token_requests.load(Ordering::SeqCst), 1);
}

#[test]
fn codex_refresh_after_a_host_clock_jump_keeps_its_full_token_lifetime() {
    assert_refresh_uses_response_time(ProviderId::Codex, false);
}

#[test]
fn forced_codex_refresh_after_a_host_clock_jump_keeps_its_full_token_lifetime() {
    assert_refresh_uses_response_time(ProviderId::Codex, true);
}

#[test]
fn grok_refresh_after_a_host_clock_jump_keeps_its_token_response_deadline() {
    assert_refresh_uses_response_time(ProviderId::Grok, false);
}

#[test]
fn forced_grok_refresh_after_a_host_clock_jump_keeps_its_token_response_deadline() {
    assert_refresh_uses_response_time(ProviderId::Grok, true);
}
