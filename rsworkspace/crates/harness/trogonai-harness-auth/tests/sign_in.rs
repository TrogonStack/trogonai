//! Starting a sign-in, and turning what comes back into a session.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_auth::poll::{BrowserPrompt, BrowserRequest, PollSeams};
use trogonai_harness_auth::secret::SecretBytes;
use trogonai_harness_auth::transport::{OAuthTransport, Request, Response, TransportError};
use trogonai_harness_auth::{
    CLIENT_ID_VARIABLE, DEFAULT_CLIENT_ID, E2E_ISSUER_VARIABLE, GrantError, ISSUER, PrepareError, SessionStore, SignIn,
    SignInError, TokenSet,
};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, MapEnvironment, NoUrlOpener, PrivateStore, Timer};
use trogonai_harness_types::Credential;

const TEAM_LIST: &str = r#"{"teams":[{"id":"rust-fixture-team","slug":"acme","name":"Acme"}]}"#;

/// An issuer that hands out a device code, and remembers who asked.
struct Issuer {
    /// A client id this issuer refuses, as one it has never heard of.
    unknown_client: Option<&'static str>,
    /// What the discovery document says the token endpoint is.
    token_endpoint: String,
    /// What the teams endpoint answers, when it answers at all.
    teams: Option<&'static str>,
    /// Every client id a device code was asked for, in order.
    asked_for: Mutex<Vec<String>>,
    /// Every address a request went to, in order.
    visited: Mutex<Vec<String>>,
}

impl Issuer {
    fn new() -> Self {
        Self {
            unknown_client: None,
            token_endpoint: format!("{ISSUER}/token"),
            teams: Some(TEAM_LIST),
            asked_for: Mutex::new(Vec::new()),
            visited: Mutex::new(Vec::new()),
        }
    }

    fn refusing(client_id: &'static str) -> Self {
        Self {
            unknown_client: Some(client_id),
            ..Self::new()
        }
    }

    fn with_token_endpoint(endpoint: &str) -> Self {
        Self {
            token_endpoint: endpoint.to_owned(),
            ..Self::new()
        }
    }

    fn without_teams() -> Self {
        Self {
            teams: None,
            ..Self::new()
        }
    }

    fn asked_for(&self) -> Vec<String> {
        self.asked_for.lock().expect("no test poisons it").clone()
    }

    fn visited(&self) -> Vec<String> {
        self.visited.lock().expect("no test poisons it").clone()
    }
}

#[async_trait]
impl OAuthTransport for Issuer {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        self.visited
            .lock()
            .expect("no test poisons it")
            .push(request.url.to_owned());
        if request.url.ends_with("/.well-known/openid-configuration") {
            let issuer = request.url.trim_end_matches("/.well-known/openid-configuration");
            return Ok(Response::accepted(SecretBytes::from_text(&format!(
                "{{\"issuer\":\"{issuer}\",\
                 \"device_authorization_endpoint\":\"{issuer}/device\",\
                 \"token_endpoint\":\"{}\"}}",
                self.token_endpoint
            ))));
        }
        if request.url.ends_with("/device") {
            let payload = request.payload.unwrap_or_default();
            let client_id = payload
                .split('&')
                .find_map(|field| field.strip_prefix("client_id="))
                .unwrap_or_default()
                .to_owned();
            let refused = self.unknown_client == Some(client_id.as_str());
            self.asked_for.lock().expect("no test poisons it").push(client_id);
            if refused {
                return Ok(Response::rejected(SecretBytes::from_text(
                    r#"{"error":"invalid_client"}"#,
                )));
            }
            return Ok(Response::accepted(SecretBytes::from_text(
                "{\"device_code\":\"device-secret\",\
                 \"user_code\":\"ABCD-EFGH\",\
                 \"verification_uri\":\"https://vercel.com/device\",\
                 \"verification_uri_complete\":\"https://vercel.com/device?code=ABCD-EFGH\",\
                 \"expires_in\":900,\
                 \"interval\":5}",
            )));
        }
        match self.teams {
            Some(body) => Ok(Response::accepted(SecretBytes::from_text(body))),
            None => Err(TransportError::Unavailable),
        }
    }
}

fn store(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    SessionStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(clock) as Arc<dyn Clock>,
        Arc::new(timer) as Arc<dyn Timer>,
    )
}

fn clock() -> Arc<FixedClock> {
    Arc::new(FixedClock::new())
}

fn grant(refresh_token: Option<&str>) -> TokenSet {
    TokenSet {
        access_token: Credential::new("access").expect("a non-empty token"),
        refresh_token: refresh_token.map(|value| Credential::new(value).expect("a token")),
        expires_in_seconds: 3_600,
        scope: "openid offline_access use:ai-gateway".to_owned(),
        token_type: "Bearer".to_owned(),
    }
}

#[test]
fn starting_a_sign_in_asks_the_issuer_for_a_code_to_put_in_front_of_a_person() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::new();
    let env = MapEnvironment::new();
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());

    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");

    assert_eq!(prepared.client_id(), DEFAULT_CLIENT_ID);
    assert_eq!(prepared.device().user_code, "ABCD-EFGH");
    assert_eq!(
        prepared.display_url(),
        "https://vercel.com/device?code=ABCD-EFGH",
        "a person who follows the address with the code in it types nothing"
    );
    assert_eq!(
        issuer.visited(),
        vec![
            format!("{ISSUER}/.well-known/openid-configuration"),
            format!("{ISSUER}/device"),
        ]
    );
}

#[test]
fn a_client_the_issuer_has_never_heard_of_falls_back_to_the_one_built_in() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::refusing("cl_stale");
    let env = MapEnvironment::new().with(CLIENT_ID_VARIABLE, "cl_stale");
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());

    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the fallback answered");

    assert_eq!(prepared.client_id(), DEFAULT_CLIENT_ID);
    assert_eq!(
        issuer.asked_for(),
        vec!["cl_stale".to_owned(), DEFAULT_CLIENT_ID.to_owned()],
        "the configured client is tried first, and only then the built-in one"
    );
}

#[test]
fn a_built_in_client_the_issuer_refuses_is_not_asked_for_twice() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::refusing(DEFAULT_CLIENT_ID);
    let env = MapEnvironment::new();
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());

    let refusal = futures_executor::block_on(sign_in.prepare()).expect_err("the issuer refused");

    assert!(matches!(refusal, PrepareError::OAuth(_)));
    assert_eq!(issuer.asked_for().len(), 1);
}

#[test]
fn a_local_issuer_that_sends_a_sign_in_off_the_machine_is_refused() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::with_token_endpoint("https://elsewhere.example/token");
    let env = MapEnvironment::new().with(E2E_ISSUER_VARIABLE, "http://127.0.0.1:4010");
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());

    let refusal = futures_executor::block_on(sign_in.prepare()).expect_err("an endpoint that leaves the machine");

    assert!(matches!(refusal, PrepareError::Issuer(_)));
    assert_eq!(
        issuer.visited().len(),
        1,
        "no code is asked for once the endpoints are refused"
    );
}

#[test]
fn a_grant_with_no_way_to_renew_it_does_not_become_a_session() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::new();
    let env = MapEnvironment::new();
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");

    let refusal = sign_in
        .grant_session(&prepared, grant(None), None)
        .expect_err("a grant that cannot be renewed");

    assert!(matches!(refusal, GrantError::NoRefreshToken));
}

#[test]
fn signing_in_stores_a_session_in_no_team_beside_the_teams_on_offer() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::new();
    let env = MapEnvironment::new();
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");

    let selection = futures_executor::block_on(sign_in.complete(&prepared, grant(Some("renew"))))
        .expect("a grant that can become a session");

    assert_eq!(selection.teams().len(), 1);
    assert_eq!(
        selection.current_team(),
        None,
        "which team is a question asked after signing in, not during"
    );
    assert_eq!(selection.session().client_id, DEFAULT_CLIENT_ID);

    futures_executor::block_on(sign_in.save(selection.session(), &CancelToken::new())).expect("a writable home");
    let stored = futures_executor::block_on(sessions.read()).expect("the session was written");
    assert_eq!(stored.access_token.expose(), "access");
    assert_eq!(stored.refresh_token.expose(), "renew");
}

#[test]
fn an_account_whose_teams_cannot_be_read_is_still_signed_in() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = Issuer::without_teams();
    let env = MapEnvironment::new();
    let time = clock();
    let sign_in = SignIn::new(&sessions, &issuer, &env, time.as_ref());
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");

    let selection = futures_executor::block_on(sign_in.complete(&prepared, grant(Some("renew"))))
        .expect("a list nobody could read is not a failed sign-in");

    assert!(selection.teams().is_empty());
}

/// A person who never asks for the browser to be opened.
#[derive(Debug)]
struct NobodyAsks;

#[async_trait]
impl BrowserRequest for NobodyAsks {
    async fn asked_within(&self, _slice: std::time::Duration) -> bool {
        false
    }
}

/// An issuer that hands out a code and then a grant, on the first poll.
struct GrantingIssuer {
    inner: Issuer,
    /// A cancel token this issuer trips as it answers the poll.
    cancels: Option<CancelToken>,
}

impl GrantingIssuer {
    fn new() -> Self {
        Self {
            inner: Issuer::new(),
            cancels: None,
        }
    }

    fn cancelling(cancel: &CancelToken) -> Self {
        Self {
            inner: Issuer::new(),
            cancels: Some(cancel.clone()),
        }
    }
}

#[async_trait]
impl OAuthTransport for GrantingIssuer {
    async fn execute(&self, request: Request<'_>) -> Result<Response, TransportError> {
        if request.url.ends_with("/token") {
            if let Some(cancel) = &self.cancels {
                cancel.cancel();
            }
            return Ok(Response::accepted(SecretBytes::from_text(
                "{\"token_type\":\"Bearer\",\
                 \"access_token\":\"at_1\",\
                 \"refresh_token\":\"rt_1\",\
                 \"expires_in\":3600,\
                 \"scope\":\"openid offline_access use:ai-gateway\"}",
            )));
        }
        self.inner.execute(request).await
    }
}

fn seams<'a>(
    time: &'a FixedTimer,
    clock: &'a FixedClock,
    cancel: &'a CancelToken,
    browser: &'a NobodyAsks,
    opener: &'a NoUrlOpener,
) -> PollSeams<'a> {
    PollSeams {
        clock,
        timer: time,
        cancel,
        browser,
        opener,
    }
}

#[test]
fn waiting_out_a_sign_in_stores_the_session_it_comes_back_with() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = GrantingIssuer::new();
    let env = MapEnvironment::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let browser = NobodyAsks;
    let opener = NoUrlOpener;
    let sign_in = SignIn::new(&sessions, &issuer, &env, &clock);
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");
    let mut prompt = BrowserPrompt::new(prepared.display_url(), false);

    let selection = futures_executor::block_on(sign_in.run(
        &prepared,
        &mut prompt,
        &seams(&timer, &clock, &cancel, &browser, &opener),
    ))
    .expect("the issuer granted");

    assert_eq!(selection.teams().len(), 1);
    let stored = futures_executor::block_on(sessions.read()).expect("the session was written");
    assert_eq!(stored.access_token.expose(), "at_1");
    assert_eq!(stored.refresh_token.expose(), "rt_1");
}

#[test]
fn waiting_for_a_cli_sign_in_does_not_store_before_the_team_is_chosen() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let issuer = GrantingIssuer::new();
    let env = MapEnvironment::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let browser = NobodyAsks;
    let opener = NoUrlOpener;
    let sign_in = SignIn::new(&sessions, &issuer, &env, &clock);
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");
    let mut prompt = BrowserPrompt::new(prepared.display_url(), false);

    let selection = futures_executor::block_on(sign_in.wait(
        &prepared,
        &mut prompt,
        &seams(&timer, &clock, &cancel, &browser, &opener),
    ))
    .expect("the issuer granted");

    assert_eq!(selection.teams().len(), 1);
    assert!(
        futures_executor::block_on(sessions.read()).is_none(),
        "the team question comes before the first session write"
    );
}

#[test]
fn a_grant_that_arrives_after_somebody_said_stop_is_not_stored() {
    let home = MemoryPrivateDir::new();
    let sessions = store(&home);
    let cancel = CancelToken::new();
    let issuer = GrantingIssuer::cancelling(&cancel);
    let env = MapEnvironment::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let browser = NobodyAsks;
    let opener = NoUrlOpener;
    let sign_in = SignIn::new(&sessions, &issuer, &env, &clock);
    let prepared = futures_executor::block_on(sign_in.prepare()).expect("the issuer answered");
    let mut prompt = BrowserPrompt::new(prepared.display_url(), false);

    let stopped = futures_executor::block_on(sign_in.run(
        &prepared,
        &mut prompt,
        &seams(&timer, &clock, &cancel, &browser, &opener),
    ))
    .expect_err("somebody said stop while the issuer was answering");

    assert!(matches!(stopped, SignInError::Cancelled));
    assert!(
        futures_executor::block_on(sessions.read()).is_none(),
        "nobody who asked to stop is signed in afterwards"
    );
}
