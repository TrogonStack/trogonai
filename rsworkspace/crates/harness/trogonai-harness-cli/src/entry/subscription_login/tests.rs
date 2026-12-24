//! Unit tests for the `entry::subscription_login` module.

use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_auth::{
    Method, OAuthTransport, Request, Response, SecretBytes, SessionStore, TransportError, random_url_safe_secret,
};
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, RecordingUrlOpener, ScriptedLoopback};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, LaunchOutcome, LoopbackError, NoEnvironment, PrivateDirHandle, Timer};
use trogonai_harness_types::Profile;
use trogonai_harness_types::provider::ProviderId;

use super::map_loopback;
use super::subscription_browser_login_applies;
use crate::surface::provider_activation::ProviderLoginFailure;

const ZEROED_STATE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const CHATGPT_ACCESS_JWT: &str = "e30.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoici1hY2N0In0sImV4cCI6MjAwMDAwMDAwMH0.signature";

#[derive(Default)]
struct GrantingTransport {
    posts: Mutex<usize>,
}

#[async_trait]
impl OAuthTransport for GrantingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        *self.posts.lock().expect("transport lock") += 1;
        assert_eq!(request.method, Method::PostForm);
        Ok(Response::accepted(SecretBytes::from_text(&format!(
            r#"{{"access_token":"{CHATGPT_ACCESS_JWT}","refresh_token":"refresh","expires_in":3600}}"#
        ))))
    }
}

/// Answers both halves of a Grok login: the token form post and the
/// userinfo read `fetch_grok_account_id` makes with the new access token.
#[derive(Default)]
struct GrokGrantingTransport {
    posts: Mutex<usize>,
    account_reads: Mutex<usize>,
}

#[async_trait]
impl OAuthTransport for GrokGrantingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        match request.method {
            Method::PostForm => {
                *self.posts.lock().expect("transport lock") += 1;
                assert!(request.url.ends_with("/oauth2/token"), "{}", request.url);
                Ok(Response::accepted(SecretBytes::from_text(
                    r#"{"access_token":"grok-access","refresh_token":"grok-refresh","expires_in":3600}"#,
                )))
            }
            Method::Get => {
                *self.account_reads.lock().expect("transport lock") += 1;
                assert!(request.url.ends_with("/oauth2/userinfo"), "{}", request.url);
                Ok(Response::accepted(SecretBytes::from_text(r#"{"sub":"acct_grok"}"#)))
            }
            other => panic!("a Grok login sends no {other:?} request"),
        }
    }
}

/// Accepts whatever it is sent and remembers where it went, so a logout
/// can be proved to revoke before it deletes without reaching the issuer.
#[derive(Default)]
struct AcceptingTransport {
    urls: Mutex<Vec<String>>,
}

#[async_trait]
impl OAuthTransport for AcceptingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        self.urls.lock().expect("transport lock").push(request.url.to_owned());
        Ok(Response::accepted(SecretBytes::from_text("{}")))
    }
}

fn session_store(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let clock = Arc::new(FixedClock::new());
    let timer = Arc::new(FixedTimer::on((*clock).clone()));
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::clone(&clock) as Arc<dyn Clock>,
        timer as Arc<dyn Timer>,
    )
}

#[test]
fn a_browser_that_never_arrives_is_an_expired_authorization() {
    assert!(matches!(
        map_loopback(LoopbackError::TimedOut),
        ProviderLoginFailure::AuthorizationExpired
    ));
}

#[test]
fn gateway_and_configured_providers_are_not_subscription_browser_logins() {
    assert!(!subscription_browser_login_applies(ProviderId::Gateway));
    assert!(!subscription_browser_login_applies(
        ProviderId::parse("custom").expect("a configured identity")
    ));
    assert!(subscription_browser_login_applies(ProviderId::Codex));
    assert!(subscription_browser_login_applies(ProviderId::Grok));
}

#[test]
fn a_codex_loopback_login_persists_the_subscription_session() {
    assert_eq!(
        random_url_safe_secret(&FixedEntropy::zeroed()).expose_text(),
        ZEROED_STATE
    );
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrantingTransport::default();
    let loopback =
        ScriptedLoopback::on_port(1455).answering(&format!("/auth/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();

    futures_executor::block_on(super::login_chatgpt(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &CancelToken::new(),
    ))
    .expect("controlled login succeeds");

    let stored = futures_executor::block_on(
        sessions
            .subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT")
            .read(),
    )
    .expect("the session was written");
    assert_eq!(stored.account_id, "r-acct");
    assert_eq!(stored.refresh_token.expose(), "refresh");
    assert_eq!(*transport.posts.lock().expect("transport lock"), 1);
    let authorize = opener.asked().first().cloned().expect("a browser was sent somewhere");
    assert!(
        authorize.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback"),
        "Codex registered the callback under localhost; the address spelling is refused \
             with invalid_authorize_request: {authorize}"
    );
}

/// Each issuer registered one spelling of its callback and matches it as text, so the host
/// is the issuer's to decide rather than the socket's.
#[test]
fn each_subscription_issuer_is_sent_the_callback_it_registered() {
    assert_eq!(super::chatgpt_redirect_uri(1455), "http://localhost:1455/auth/callback");
    assert_eq!(super::grok_redirect_uri(1455), "http://127.0.0.1:1455/callback");
}

#[test]
fn cancelling_codex_login_before_the_callback_writes_no_session() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrantingTransport::default();
    let loopback =
        ScriptedLoopback::on_port(1455).answering(&format!("/auth/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = futures_executor::block_on(super::login_chatgpt(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &cancel,
    ));

    assert!(matches!(outcome, Err(ProviderLoginFailure::Failed)));
    assert!(
        futures_executor::block_on(
            sessions
                .subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT")
                .read(),
        )
        .is_none()
    );
    assert_eq!(*transport.posts.lock().expect("transport lock"), 0);
}

#[test]
fn logout_removes_a_persisted_codex_session() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrantingTransport::default();
    let loopback =
        ScriptedLoopback::on_port(1455).answering(&format!("/auth/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    futures_executor::block_on(super::login_chatgpt(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &cancel,
    ))
    .expect("login");

    let store = sessions.subscription_store(Profile::CHATGPT_AUTH_FILE, "chatgpt-auth.lock", "ChatGPT");
    let deletion = futures_executor::block_on(async {
        store
            .begin(&cancel)
            .await
            .expect("writable")
            .delete()
            .await
            .expect("deleted")
    });
    assert_eq!(deletion, trogonai_harness_auth::DeleteOutcome::Deleted);
    assert!(futures_executor::block_on(store.read()).is_none());
}
#[test]
fn a_grok_loopback_login_persists_the_subscription_session() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrokGrantingTransport::default();
    let loopback = ScriptedLoopback::on_port(8976).answering(&format!("/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();

    futures_executor::block_on(super::login_grok(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &CancelToken::new(),
    ))
    .expect("controlled login succeeds");

    let stored = futures_executor::block_on(
        sessions
            .subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok")
            .read(),
    )
    .expect("the session was written");
    assert_eq!(stored.account_id, "acct_grok");
    assert_eq!(stored.access_token.expose(), "grok-access");
    assert_eq!(stored.refresh_token.expose(), "grok-refresh");
    assert_eq!(*transport.posts.lock().expect("transport lock"), 1);
    assert_eq!(*transport.account_reads.lock().expect("transport lock"), 1);
    assert_eq!(loopback.openings()[0].path, "/callback");
    assert!(opener.asked()[0].starts_with("https://auth.x.ai/oauth2/authorize?"));
}

#[test]
fn cancelling_grok_login_before_the_callback_writes_no_session() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrokGrantingTransport::default();
    let loopback = ScriptedLoopback::on_port(8976).answering(&format!("/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let outcome = futures_executor::block_on(super::login_grok(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &cancel,
    ));

    assert!(matches!(outcome, Err(ProviderLoginFailure::Failed)));
    assert!(
        futures_executor::block_on(
            sessions
                .subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok")
                .read(),
        )
        .is_none()
    );
    assert_eq!(*transport.posts.lock().expect("transport lock"), 0);
    assert_eq!(*transport.account_reads.lock().expect("transport lock"), 0);
}

#[test]
fn a_denied_grok_callback_is_an_authorization_denial() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let transport = GrokGrantingTransport::default();
    let loopback =
        ScriptedLoopback::on_port(8976).answering(&format!("/callback?error=access_denied&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();

    let outcome = futures_executor::block_on(super::login_grok(
        &sessions,
        &transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &CancelToken::new(),
    ));

    assert!(matches!(outcome, Err(ProviderLoginFailure::AuthorizationDenied)));
    assert_eq!(
        *transport.posts.lock().expect("transport lock"),
        0,
        "a denial is never exchanged for tokens"
    );
    assert!(
        futures_executor::block_on(
            sessions
                .subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok")
                .read(),
        )
        .is_none()
    );
}

#[test]
fn logout_removes_a_persisted_grok_session() {
    let home = MemoryPrivateDir::new();
    let sessions = session_store(&home);
    let login_transport = GrokGrantingTransport::default();
    let loopback = ScriptedLoopback::on_port(8976).answering(&format!("/callback?code=auth-code&state={ZEROED_STATE}"));
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let clock = FixedClock::new();
    let cancel = CancelToken::new();

    futures_executor::block_on(super::login_grok(
        &sessions,
        &login_transport,
        &NoEnvironment,
        &clock,
        &FixedEntropy::zeroed(),
        &loopback,
        &opener,
        &cancel,
    ))
    .expect("login");

    let store = sessions.subscription_store(Profile::GROK_AUTH_FILE, "grok-auth.lock", "Grok");
    let revoker = AcceptingTransport::default();
    let outcome = futures_executor::block_on(trogonai_harness_auth::grok_logout(
        &store,
        &revoker,
        &NoEnvironment,
        &cancel,
    ))
    .expect("logout");

    assert_eq!(outcome.deletion, trogonai_harness_auth::DeleteOutcome::Deleted);
    assert!(!outcome.revocation_failed);
    assert!(
        revoker.urls.lock().expect("transport lock")[0].ends_with("/oauth2/revoke"),
        "the refresh token is revoked at the issuer before the file goes"
    );
    assert!(futures_executor::block_on(store.read()).is_none());
}
