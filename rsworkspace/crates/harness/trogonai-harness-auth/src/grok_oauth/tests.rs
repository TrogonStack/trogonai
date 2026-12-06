use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::MapEnvironment;

use super::*;
use crate::secret::SecretBytes;
use crate::transport::{OAuthTransport, Response, TransportError};

#[derive(Default)]
struct CapturingTransport {
    last_method: Mutex<Option<Method>>,
    last_payload: Mutex<String>,
}

#[async_trait]
impl OAuthTransport for CapturingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        *self.last_method.lock().expect("lock") = Some(request.method);
        if let Some(payload) = request.payload {
            *self.last_payload.lock().expect("lock") = payload.to_owned();
        }
        Ok(Response::accepted(SecretBytes::from_text(
            r#"{"access_token":"access","refresh_token":"refresh","expires_in":3600}"#,
        )))
    }
}

#[test]
fn the_grok_authorization_code_exchange_posts_pkce_form_fields() {
    let transport = Arc::new(CapturingTransport::default());
    let env = MapEnvironment::new();
    let code = Credential::new("auth-code").expect("credential");
    let tokens = futures_executor::block_on(exchange_grok_authorization_code(
        transport.as_ref(),
        &env,
        &code,
        "verifier-value",
        "http://127.0.0.1:8976/callback",
        None,
    ))
    .expect("tokens");
    assert_eq!(tokens.access_token.expose(), "access");
    assert_eq!(tokens.refresh_token.expose(), "refresh");
    assert_eq!(tokens.expires_in_seconds, 3600);
    assert_eq!(*transport.last_method.lock().expect("lock"), Some(Method::PostForm));
    let payload = transport.last_payload.lock().expect("lock").clone();
    assert!(payload.contains("grant_type=authorization_code"));
    assert!(payload.contains("code=auth-code"));
    assert!(payload.contains("code_verifier=verifier-value"));
    assert!(payload.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8976%2Fcallback"));
}

#[test]
fn the_browser_authorization_url_uses_pkce_without_device_authentication() {
    let url = build_browser_authorization_url(
        "https://auth.x.ai",
        "http://127.0.0.1:8976/callback",
        "challenge-value",
        "state-value",
    );
    assert!(url.starts_with("https://auth.x.ai/oauth2/authorize?"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("code_challenge=challenge-value"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=state-value"));
    assert!(url.contains("referrer=trogonai"));
    assert!(!url.contains("nonce"));
    assert!(!url.contains("device"));
}

#[test]
fn stale_grok_callbacks_with_the_wrong_state_are_failures_not_unrelated() {
    assert!(matches!(
        classify_grok_browser_callback("/callback?code=stale&state=other", "expected"),
        ClassifiedCallback::Failed(GrokCallbackError::StateMismatch)
    ));
    assert!(matches!(
        classify_grok_browser_callback("/callback?error=access_denied&state=other", "expected"),
        ClassifiedCallback::Failed(GrokCallbackError::StateMismatch)
    ));
}

#[test]
fn a_current_grok_denial_is_reported_as_a_failure() {
    assert!(matches!(
        classify_grok_browser_callback("/callback?error=access_denied&state=expected", "expected"),
        ClassifiedCallback::Failed(GrokCallbackError::AuthorizationFailed)
    ));
}

#[test]
fn the_grok_callback_requires_the_exact_path_and_state() {
    let callback =
        parse_grok_browser_callback("/callback?code=auth%20code&state=expected", "expected").expect("accepted");
    assert_eq!(callback.code.expose(), "auth code");
    assert!(matches!(
        parse_grok_browser_callback("/callback?code=auth&state=other", "expected"),
        Err(GrokCallbackError::StateMismatch)
    ));
    assert!(matches!(
        parse_grok_browser_callback("/other?code=auth&state=expected", "expected"),
        Err(GrokCallbackError::InvalidCallback)
    ));
}

use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, PrivateStore, Timer};
use trogonai_harness_types::Profile;

#[derive(Default)]
struct RevokeTransport {
    urls: Mutex<Vec<String>>,
    reject: bool,
}

#[async_trait]
impl OAuthTransport for RevokeTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        self.urls.lock().expect("lock").push(request.url.to_owned());
        if self.reject {
            return Ok(Response::rejected(SecretBytes::from_text("unavailable")));
        }
        Ok(Response::accepted(SecretBytes::from_text("{}")))
    }
}

struct FakeTime {
    elapsed: Mutex<std::time::Duration>,
}

impl Default for FakeTime {
    fn default() -> Self {
        Self {
            elapsed: Mutex::new(std::time::Duration::ZERO),
        }
    }
}

impl Clock for FakeTime {
    fn now(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + *self.elapsed.lock().expect("lock")
    }

    fn elapsed(&self) -> std::time::Duration {
        *self.elapsed.lock().expect("lock")
    }
}

#[async_trait]
impl Timer for FakeTime {
    async fn sleep(&self, duration: std::time::Duration) {
        *self.elapsed.lock().expect("lock") += duration;
    }
}

fn grok_store(home: &Arc<MemoryPrivateDir>) -> SubscriptionSessionStore {
    let time = Arc::new(FakeTime::default());
    SubscriptionSessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Profile::GROK_AUTH_FILE,
        "grok-auth.lock",
        "Grok",
        Arc::clone(&time) as Arc<dyn Clock>,
        time as Arc<dyn Timer>,
    )
}

fn grok_session() -> SubscriptionSession {
    SubscriptionSession {
        access_token: Credential::new("access").expect("token"),
        refresh_token: Credential::new("refresh").expect("token"),
        expires_at: UnixMillis::new(1),
        account_id: "acct_grok".to_owned(),
    }
}

#[test]
fn grok_logout_revokes_the_refresh_token_then_removes_the_session() {
    let home = MemoryPrivateDir::new();
    let store = grok_store(&home);
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&grok_session())
            .await
            .expect("saved");
    });
    let transport = RevokeTransport::default();
    let env = MapEnvironment::from_iter([("TROGONAI_AGENT_E2E_GROK_REVOKE_URL", "http://127.0.0.1:1/revoke")]);
    let outcome = futures_executor::block_on(logout(&store, &transport, &env, &CancelToken::new())).expect("logout");
    assert_eq!(outcome.deletion, DeleteOutcome::Deleted);
    assert!(!outcome.revocation_failed);
    assert!(transport.urls.lock().expect("lock")[0].contains("/revoke"));
    assert!(futures_executor::block_on(store.read()).is_none());
}

#[test]
fn grok_logout_still_removes_the_session_when_revocation_fails() {
    let home = MemoryPrivateDir::new();
    let store = grok_store(&home);
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&grok_session())
            .await
            .expect("saved");
    });
    let transport = RevokeTransport {
        reject: true,
        ..RevokeTransport::default()
    };
    let env = MapEnvironment::from_iter([("TROGONAI_AGENT_E2E_GROK_REVOKE_URL", "http://127.0.0.1:1/revoke")]);
    let outcome = futures_executor::block_on(logout(&store, &transport, &env, &CancelToken::new())).expect("logout");
    assert_eq!(outcome.deletion, DeleteOutcome::Deleted);
    assert!(outcome.revocation_failed);
    assert!(futures_executor::block_on(store.read()).is_none());
}
/// Answers a refresh post and the userinfo read that follows it.
struct RefreshingTransport {
    posts: Mutex<usize>,
    account_reads: Mutex<usize>,
    refusal: Option<&'static str>,
    account_id: &'static str,
}

impl Default for RefreshingTransport {
    fn default() -> Self {
        Self {
            posts: Mutex::new(0),
            account_reads: Mutex::new(0),
            refusal: None,
            account_id: "acct_grok",
        }
    }
}

#[async_trait]
impl OAuthTransport for RefreshingTransport {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        match request.method {
            Method::PostForm => {
                *self.posts.lock().expect("lock") += 1;
                if let Some(body) = self.refusal {
                    return Ok(Response::rejected(SecretBytes::from_text(body)));
                }
                assert!(
                    request
                        .payload
                        .expect("a refresh carries a form")
                        .contains("grant_type=refresh_token")
                );
                Ok(Response::accepted(SecretBytes::from_text(
                    r#"{"access_token":"fresh-access","refresh_token":"rotated","expires_in":3600}"#,
                )))
            }
            Method::Get => {
                *self.account_reads.lock().expect("lock") += 1;
                Ok(Response::accepted(SecretBytes::from_text(&format!(
                    r#"{{"sub":"{}"}}"#,
                    self.account_id
                ))))
            }
            other => panic!("a Grok refresh sends no {other:?} request"),
        }
    }
}

#[test]
fn an_expired_grok_session_is_refreshed_and_rewritten_on_a_controlled_transport() {
    let home = MemoryPrivateDir::new();
    let store = grok_store(&home);
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&grok_session())
            .await
            .expect("saved");
    });
    let transport = RefreshingTransport::default();

    let loaded = futures_executor::block_on(load_grok_access(
        &store,
        &transport,
        &MapEnvironment::new(),
        &FakeTime {
            elapsed: Mutex::new(std::time::Duration::from_secs(10)),
        },
        SubscriptionRefresh::IfNeeded,
        &CancelToken::new(),
        &Tracer::disabled(),
    ))
    .expect("the refresh succeeds")
    .expect("a session remains");

    assert_eq!(loaded.access_token.expose(), "fresh-access");
    assert_eq!(loaded.account_id, "acct_grok");
    assert_eq!(*transport.posts.lock().expect("lock"), 1);
    assert_eq!(*transport.account_reads.lock().expect("lock"), 1);
    let rewritten = futures_executor::block_on(store.read()).expect("rewritten");
    assert_eq!(
        rewritten.refresh_token.expose(),
        "rotated",
        "a rotated refresh token that is not written back cannot renew again"
    );
    assert_eq!(rewritten.access_token.expose(), "fresh-access");
    assert_eq!(rewritten.expires_at, UnixMillis::new(3_610_000));
}

#[test]
fn a_refused_grok_refresh_retires_the_session_rather_than_leaving_it_readable() {
    let home = MemoryPrivateDir::new();
    let store = grok_store(&home);
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&grok_session())
            .await
            .expect("saved");
    });
    let transport = RefreshingTransport {
        refusal: Some(r#"{"error":"invalid_grant"}"#),
        ..RefreshingTransport::default()
    };

    let outcome = futures_executor::block_on(load_grok_access(
        &store,
        &transport,
        &MapEnvironment::new(),
        &FakeTime {
            elapsed: Mutex::new(std::time::Duration::from_secs(10)),
        },
        SubscriptionRefresh::IfNeeded,
        &CancelToken::new(),
        &Tracer::disabled(),
    ));

    assert!(matches!(outcome, Err(CredentialError::OAuth(OAuthError::InvalidGrant))));
    assert_eq!(*transport.account_reads.lock().expect("lock"), 0);
    assert!(
        futures_executor::block_on(store.read()).is_none(),
        "a refresh token the issuer has retired must not stay on disk to be tried again"
    );
}

#[test]
fn a_stored_read_of_an_expired_grok_session_never_reaches_the_transport() {
    let home = MemoryPrivateDir::new();
    let store = grok_store(&home);
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&grok_session())
            .await
            .expect("saved");
    });
    let transport = RefreshingTransport::default();

    let loaded = futures_executor::block_on(load_grok_access(
        &store,
        &transport,
        &MapEnvironment::new(),
        &FakeTime {
            elapsed: Mutex::new(std::time::Duration::from_secs(10)),
        },
        SubscriptionRefresh::Stored,
        &CancelToken::new(),
        &Tracer::disabled(),
    ))
    .expect("a stored read cannot fail")
    .expect("a session remains");

    assert_eq!(loaded.access_token.expose(), "access");
    assert_eq!(*transport.posts.lock().expect("lock"), 0);
}
