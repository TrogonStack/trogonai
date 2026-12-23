use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl},
};
use axum::{
    Form, Json, Router,
    extract::{Query, State},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use board_runtime::{Store, access::Caller};
use board_server::{
    Gateway,
    auth::Authority,
    sign_in::{
        BrowserRoutes, BrowserSessions, BrowserSignIn, ProviderMetadata, SessionId, SignInReadiness, SignInSetup,
    },
};
use connectrpc::{ConnectError, ErrorCode, Protocol};
use http::{
    HeaderMap, StatusCode,
    header::{AUTHORIZATION, LOCATION},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use ulid::Ulid;

use super::{TestAuthority, api, common};

const ISSUER: &str = "https://issuer.example.invalid";
const TENANT: &str = "board-test";
const CLIENT: &str = "board-web";
const SECRET: &str = "client secret: with reserved & characters";
const SUBJECT: &str = "oidc-owner";
const DISPLAY_NAME: &str = "ada";
const KEY_ID: &str = "browser-auth-test";

struct Keys {
    encoding: EncodingKey,
    jwks: JwkSet,
}

fn keys() -> anyhow::Result<Keys> {
    let private = RsaPrivateKey::new(&mut OsRng, 2048)?;
    let public = private.to_public_key();
    let jwks = serde_json::from_value(json!({"keys":[{
        "kty": "RSA",
        "alg": "RS256",
        "kid": KEY_ID,
        "use": "sig",
        "key_ops": ["verify"],
        "n": URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
        "e": URL_SAFE_NO_PAD.encode(public.e().to_bytes_be()),
    }]}))?;
    Ok(Keys {
        encoding: EncodingKey::from_rsa_der(private.to_pkcs1_der()?.as_bytes()),
        jwks,
    })
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn mint(keys: &Keys, nonce: &str) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(KEY_ID.into());
    encode(
        &header,
        &json!({
            "iss": ISSUER,
            "sub": SUBJECT,
            "aud": CLIENT,
            "azp": CLIENT,
            "nonce": nonce,
            "preferred_username": DISPLAY_NAME,
            "iat": now(),
            "exp": now() + 300,
        }),
        &keys.encoding,
    )
    .unwrap()
}

struct PendingAuthorization {
    nonce: String,
    challenge: String,
    redirect_uri: String,
    state: String,
}

struct Grant {
    nonce: String,
    challenge: String,
    redirect_uri: String,
}

struct IdpState {
    expected_redirect_uri: String,
    pending: HashMap<String, PendingAuthorization>,
    grants: HashMap<String, Grant>,
    authorize_requests: usize,
    consent_requests: usize,
    token_requests: usize,
    client_authenticated: bool,
    pkce_verified: bool,
    issued_subject: Option<String>,
}

struct FakeIdp {
    origin: String,
    keys: Keys,
    state: Mutex<IdpState>,
}

impl FakeIdp {
    async fn start(expected_redirect_uri: String) -> anyhow::Result<Arc<Self>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let idp = Arc::new(Self {
            origin,
            keys: keys()?,
            state: Mutex::new(IdpState {
                expected_redirect_uri,
                pending: HashMap::new(),
                grants: HashMap::new(),
                authorize_requests: 0,
                consent_requests: 0,
                token_requests: 0,
                client_authenticated: false,
                pkce_verified: false,
                issued_subject: None,
            }),
        });
        let router = Router::new()
            .route("/authorize", get(authorize).post(consent))
            .route("/token", post(token))
            .with_state(idp.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Ok(idp)
    }

    fn origin(&self) -> &str {
        &self.origin
    }

    fn jwks(&self) -> JwkSet {
        self.keys.jwks.clone()
    }

    fn assert_completed(&self) {
        let state = self.state.lock().unwrap();
        assert_eq!(state.authorize_requests, 1);
        assert_eq!(state.consent_requests, 1);
        assert_eq!(state.token_requests, 1);
        assert!(
            state.client_authenticated,
            "token endpoint did not validate the client secret"
        );
        assert!(state.pkce_verified, "token endpoint did not validate PKCE");
        assert_eq!(state.issued_subject.as_deref(), Some(SUBJECT));
        assert!(state.pending.is_empty());
        assert!(state.grants.is_empty(), "the authorization code was not spent");
    }
}

fn see_other(location: &str) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(location) = http::HeaderValue::from_str(location) {
        response.headers_mut().insert(LOCATION, location);
    }
    response
}

fn oauth_error(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({"error": error}))).into_response()
}

async fn authorize(State(idp): State<Arc<FakeIdp>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let expected_redirect_uri = idp.state.lock().unwrap().expected_redirect_uri.clone();
    let valid = query.get("client_id").map(String::as_str) == Some(CLIENT)
        && query.get("response_type").map(String::as_str) == Some("code")
        && query.get("redirect_uri") == Some(&expected_redirect_uri)
        && query
            .get("scope")
            .is_some_and(|scope| scope.split_whitespace().any(|scope| scope == "openid"))
        && query.get("code_challenge_method").map(String::as_str) == Some("S256")
        && query
            .get("code_challenge")
            .is_some_and(|challenge| !challenge.is_empty())
        && query.get("state").is_some_and(|state| !state.is_empty())
        && query.get("nonce").is_some_and(|nonce| !nonce.is_empty());
    if !valid {
        return (StatusCode::BAD_REQUEST, Html("invalid authorization request")).into_response();
    }
    let request = PendingAuthorization {
        nonce: query["nonce"].clone(),
        challenge: query["code_challenge"].clone(),
        redirect_uri: query["redirect_uri"].clone(),
        state: query["state"].clone(),
    };
    let request_id = Ulid::generate().to_string();
    let mut state = idp.state.lock().unwrap();
    state.authorize_requests += 1;
    state.pending.insert(request_id.clone(), request);
    drop(state);
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Authorize Board</title></head>\
         <body><h1>Authorize Board</h1><p>Board is requesting access as {DISPLAY_NAME}.</p>\
         <form method=\"post\" action=\"/authorize\">\
         <input type=\"hidden\" name=\"request_id\" value=\"{request_id}\">\
         <button type=\"submit\">Approve</button></form></body></html>"
    );
    (StatusCode::OK, Html(body)).into_response()
}

async fn consent(State(idp): State<Arc<FakeIdp>>, Form(form): Form<HashMap<String, String>>) -> Response {
    let Some(request_id) = form.get("request_id") else {
        return (StatusCode::BAD_REQUEST, Html("missing consent request")).into_response();
    };
    let mut state = idp.state.lock().unwrap();
    let Some(request) = state.pending.remove(request_id) else {
        return (StatusCode::BAD_REQUEST, Html("unknown consent request")).into_response();
    };
    state.consent_requests += 1;
    let code = Ulid::generate().to_string();
    state.grants.insert(
        code.clone(),
        Grant {
            nonce: request.nonce,
            challenge: request.challenge,
            redirect_uri: request.redirect_uri.clone(),
        },
    );
    drop(state);

    let mut location = url::Url::parse(&request.redirect_uri).unwrap();
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &request.state);
    see_other(location.as_str())
}

fn expected_basic_credentials() -> String {
    let encode = |value: &str| url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
    format!(
        "Basic {}",
        STANDARD.encode(format!("{}:{}", encode(CLIENT), encode(SECRET)))
    )
}

async fn token(State(idp): State<Arc<FakeIdp>>, headers: HeaderMap, body: String) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let mut state = idp.state.lock().unwrap();
    state.token_requests += 1;
    let expected = expected_basic_credentials();
    if headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(expected.as_str()) {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    state.client_authenticated = true;
    let Some(grant) = form.get("code").and_then(|code| state.grants.remove(code)) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri") != Some(&grant.redirect_uri)
        || URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != grant.challenge
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
    }
    state.pkce_verified = true;
    state.issued_subject = Some(SUBJECT.into());
    let id_token = mint(&idp.keys, &grant.nonce);
    (
        StatusCode::OK,
        Json(json!({
            "access_token": "opaque",
            "token_type": "Bearer",
            "id_token": id_token,
        })),
    )
        .into_response()
}

struct BrowserAuthority {
    sessions: BrowserSessions,
    inner: TestAuthority,
}

#[async_trait::async_trait]
impl Authority for BrowserAuthority {
    fn supports_github_claims(&self) -> bool {
        self.inner.supports_github_claims()
    }

    async fn caller(
        &self,
        store: &Store,
        board: &str,
        bearer: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        self.inner.caller(store, board, bearer, profile).await
    }

    async fn session_caller(
        &self,
        store: &Store,
        board: &str,
        session: &SessionId,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        let identity = self
            .sessions
            .resolve(session)
            .await
            .map_err(|_| ConnectError::new(ErrorCode::Unavailable, "session store unavailable"))?
            .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "browser session expired or unknown"))?;
        self.inner.caller(store, board, &identity.subject, profile).await
    }

    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        self.inner.assignment_ids().await
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        self.inner.assignment_identity(store, board, id).await
    }

    async fn is_vercel_project_member(&self, caller: &Caller, team: &str, environment: &str) -> anyhow::Result<bool> {
        self.inner.is_vercel_project_member(caller, team, environment).await
    }

    async fn recall(
        &self,
        store: &Store,
        board: &str,
        owner: &board_domain::watcher::Owner,
    ) -> anyhow::Result<Option<Caller>> {
        self.inner.recall(store, board, owner).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn oidc_login_callback_and_logout_in_chromium() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    store.provision_starter_definitions().await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let idp = FakeIdp::start(format!("{endpoint}/auth/callback")).await?;
    let issuer = OidcIssuerUrl::parse(ISSUER)?;
    let discovery = serde_json::to_vec(&json!({
        "issuer": ISSUER,
        "authorization_endpoint": format!("{}/authorize", idp.origin()),
        "token_endpoint": format!("{}/token", idp.origin()),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
        "scopes_supported": ["openid", "profile", "email"],
    }))?;
    let provider = ProviderMetadata::from_document(&issuer, &discovery, None)?;
    let id_tokens = Arc::new(JwksOidcVerifier::with_static_jwks(
        issuer.clone(),
        vec![CLIENT.into()],
        idp.jwks(),
    ));
    let sign_in = Arc::new(
        BrowserSignIn::open(
            &js,
            SignInSetup {
                public_url: board_server::sign_in::PublicUrl::parse(&endpoint)?,
                client_id: board_server::sign_in::ClientId::parse(CLIENT)?,
                client_secret: board_server::sign_in::ClientSecret::parse(SECRET)?,
                session_lifetime: board_server::sign_in::SessionLifetime::default(),
                issuer,
                provider,
                id_tokens,
                tenant: AudienceAccount::try_new(TENANT)?,
                http: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()?,
            },
        )
        .await?,
    );
    let auth = Arc::new(BrowserAuthority {
        sessions: sign_in.sessions(),
        inner: TestAuthority {
            owner: SUBJECT.into(),
            observer: "oidc-observer".into(),
        },
    });
    let gateway = Gateway {
        store,
        auth: auth.clone(),
    };
    let router = BrowserRoutes::SignIn(SignInReadiness::ready(sign_in)).mount(
        gateway.router(),
        None,
        &super::dashboard_features(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await });

    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(SUBJECT), None)?;
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Browser OIDC".into())),
            ..Default::default()
        })
        .await?;

    let output = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/browser-auth.mjs"))
        .env("BOARD_ENDPOINT", &endpoint)
        .env("BOARD_ID", &board)
        .env("BOARD_IDP_ORIGIN", idp.origin())
        .env("BOARD_ISSUER", ISSUER)
        .env("BOARD_EXPECT_SUBJECT", SUBJECT)
        .env("BOARD_EXPECT_DISPLAY_NAME", DISPLAY_NAME)
        .output()?;
    anyhow::ensure!(
        output.status.success(),
        "browser OIDC workflow failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["loginStatus"], 303);
    assert_eq!(result["callbackStatus"], 303);
    assert_eq!(result["logoutStatus"], 204);
    assert_eq!(result["sessionStatus"], 200);
    assert_eq!(result["sessionAfterLogoutStatus"], 401);
    assert!(result["sessionTagMatches"].as_bool().unwrap());
    idp.assert_completed();

    server.abort();
    Ok(())
}
