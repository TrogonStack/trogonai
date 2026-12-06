use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::MapEnvironment;

use super::*;
use crate::secret::SecretBytes;
use crate::subscription_session::SubscriptionSession;
use crate::subscription_session_store::SubscriptionSessionStore;
use crate::transport::{OAuthTransport, Response, TransportError};
use std::time::SystemTime;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, PrivateDirHandle, Timer, Tracer};
use trogonai_harness_types::{Credential, Profile, UnixMillis};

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
fn terminal_codex_refresh_bodies_require_sign_in_again() {
    assert!(chatgpt_refresh_requires_sign_in(r#"{"error":"refresh_token_expired"}"#));
    assert!(chatgpt_refresh_requires_sign_in(r#"{"error":"invalid_grant"}"#));
    assert!(!chatgpt_refresh_requires_sign_in(r#"{"error":"server_error"}"#));
}

#[test]
fn the_codex_authorization_code_exchange_posts_pkce_form_fields() {
    let transport = Arc::new(CapturingTransport::default());
    let env = MapEnvironment::new();
    let code = Credential::new("auth-code").expect("credential");
    let tokens = futures_executor::block_on(exchange_chatgpt_authorization_code(
        transport.as_ref(),
        &env,
        &code,
        "verifier-value",
        "http://localhost:1455/auth/callback",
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
    assert!(payload.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback"));
}

#[test]
fn the_browser_authorization_url_uses_pkce_without_device_authentication() {
    let url = build_browser_authorization_url(
        "https://auth.openai.com",
        "http://localhost:1455/auth/callback",
        "challenge-value",
        "state-value",
    );
    assert!(url.starts_with("https://auth.openai.com/oauth/authorize?"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("code_challenge=challenge-value"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=state-value"));
    assert!(url.contains("originator=trogonai"));
    assert!(!url.contains("device"));
}

#[test]
fn stale_codex_callbacks_with_the_wrong_state_stay_unrelated() {
    assert!(matches!(
        classify_chatgpt_browser_callback("/auth/callback?code=stale&state=other", "expected"),
        ClassifiedCallback::Unrelated
    ));
    assert!(matches!(
        classify_chatgpt_browser_callback("/auth/callback?error=access_denied&state=other", "expected"),
        ClassifiedCallback::Unrelated
    ));
}

#[test]
fn a_current_codex_denial_is_reported_as_a_failure() {
    assert!(matches!(
        classify_chatgpt_browser_callback("/auth/callback?error=access_denied&state=expected", "expected"),
        ClassifiedCallback::Failed(ChatGptCallbackError::AuthorizationFailed)
    ));
}

#[test]
fn the_codex_callback_requires_the_exact_path_and_state() {
    let callback =
        parse_chatgpt_browser_callback("/auth/callback?code=auth%20code&state=expected", "expected").expect("accepted");
    assert_eq!(callback.code.expose(), "auth code");
    assert!(matches!(
        parse_chatgpt_browser_callback("/auth/callback?code=auth&state=other", "expected"),
        Err(ChatGptCallbackError::StateMismatch)
    ));
    assert!(matches!(
        parse_chatgpt_browser_callback("/other?code=auth&state=expected", "expected"),
        Err(ChatGptCallbackError::InvalidCallback)
    ));
}

/// The token the issuer actually mints is signed, and its account has to
/// be readable out of it: a decoder that takes only `header.payload`
/// refuses every real sign-in once the browser has already succeeded.
#[test]
fn the_account_is_read_out_of_a_signed_access_token() {
    const CLAIMS: &str = "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoicnVzdC1hY2N0LTEyMyJ9LCJleHAiOjIwMDAwMDAwMDB9";

    assert_eq!(
        extract_account_id(&format!("e30.{CLAIMS}.signature")).expect("a signed token"),
        "rust-acct-123"
    );
    assert_eq!(
        extract_account_id(&format!("e30.{CLAIMS}")),
        Err(OAuthError::InvalidResponse),
        "an unsigned pair is not a token the issuer minted"
    );
    assert_eq!(
        extract_account_id(&format!("e30.{CLAIMS}.signature.extra")),
        Err(OAuthError::InvalidResponse)
    );
}

#[test]
fn an_expired_codex_session_is_refreshed_and_rewritten_on_a_controlled_transport() {
    const ACCESS_JWT: &str = "e30.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoicnVzdC1hY2N0LTEyMyJ9LCJleHAiOjIwMDAwMDAwMDB9.signature";

    struct FrozenClock;

    impl Clock for FrozenClock {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10)
        }

        fn elapsed(&self) -> std::time::Duration {
            std::time::Duration::from_secs(10)
        }
    }

    #[async_trait]
    impl Timer for FrozenClock {
        async fn sleep(&self, _duration: std::time::Duration) {}
    }

    struct RefreshingTransport {
        posts: Mutex<usize>,
    }

    #[async_trait]
    impl OAuthTransport for RefreshingTransport {
        async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
            *self.posts.lock().expect("lock") += 1;
            assert_eq!(request.method, Method::PostJson);
            Ok(Response::accepted(SecretBytes::from_text(&format!(
                r#"{{"access_token":"{ACCESS_JWT}","refresh_token":"rotated","expires_in":3600}}"#
            ))))
        }
    }

    let home = MemoryPrivateDir::new();
    let time = Arc::new(FrozenClock);
    let store = SubscriptionSessionStore::new(
        PrivateStore::new(Arc::clone(&home) as Arc<dyn PrivateDirHandle>),
        Profile::CHATGPT_AUTH_FILE,
        "chatgpt-auth.lock",
        "ChatGPT",
        Arc::clone(&time) as Arc<dyn Clock>,
        time as Arc<dyn Timer>,
    );
    futures_executor::block_on(async {
        store
            .begin(&CancelToken::new())
            .await
            .expect("writable")
            .save(&SubscriptionSession {
                access_token: Credential::new("stale").expect("token"),
                refresh_token: Credential::new("refresh").expect("token"),
                expires_at: UnixMillis::new(1),
                account_id: "rust-acct-123".to_owned(),
            })
            .await
            .expect("saved");
    });
    let transport = RefreshingTransport { posts: Mutex::new(0) };
    let loaded = futures_executor::block_on(load_chatgpt_access(
        &store,
        &transport,
        &MapEnvironment::new(),
        &FrozenClock,
        SubscriptionRefresh::IfNeeded,
        &CancelToken::new(),
        &Tracer::disabled(),
    ))
    .expect("refresh succeeds")
    .expect("a session remains");

    assert_eq!(loaded.account_id, "rust-acct-123");
    assert_eq!(loaded.access_token.expose(), ACCESS_JWT);
    assert_eq!(*transport.posts.lock().expect("lock"), 1);
    let rewritten = futures_executor::block_on(store.read()).expect("rewritten");
    assert_eq!(rewritten.refresh_token.expose(), "rotated");
}
