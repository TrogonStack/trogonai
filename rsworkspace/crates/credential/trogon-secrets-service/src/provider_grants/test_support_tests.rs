use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use trogon_std::SecretString;
use trogon_std::env::{ReadEnv, SystemEnv};

use super::TokenEndpoint;

pub(crate) struct LoopbackRefreshProvider {
    pub(crate) endpoint: TokenEndpoint,
    state: Arc<Mutex<RefreshState>>,
    server: JoinSet<()>,
}

struct RefreshState {
    generation: u32,
    requests: usize,
    authorization: Authorization,
}

enum Authorization {
    Waiting { redirect: url::Url },
    Issued { redirect: url::Url, challenge: String },
    Active,
}

impl LoopbackRefreshProvider {
    pub(crate) async fn start() -> Self {
        Self::serve(Authorization::Active).await
    }

    pub(crate) async fn start_unconnected(redirect: url::Url) -> Self {
        Self::serve(Authorization::Waiting { redirect }).await
    }

    async fn serve(authorization: Authorization) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind OAuth fixture");
        Self::serve_on(listener, authorization)
    }

    fn serve_on(listener: TcpListener, authorization: Authorization) -> Self {
        let address = listener.local_addr().expect("fixture address");
        let state = Arc::new(Mutex::new(RefreshState {
            generation: 1,
            requests: 0,
            authorization,
        }));
        let app = Router::new()
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/resource", get(resource))
            .with_state(Arc::clone(&state));
        let mut server = JoinSet::new();
        server.spawn(async move { axum::serve(listener, app).await.expect("serve OAuth fixture") });
        Self {
            endpoint: TokenEndpoint::parse_fixture(&format!("http://{address}/token")).expect("fixture endpoint"),
            state,
            server,
        }
    }

    pub(crate) fn requests(&self) -> usize {
        self.state.lock().expect("provider refresh state").requests
    }

    pub(crate) fn resource_url(&self) -> url::Url {
        self.endpoint.as_url().join("/resource").expect("fixture resource")
    }

    pub(crate) async fn request_code(
        &self,
        client: &reqwest::Client,
        redirect: &url::Url,
        verifier: &str,
    ) -> SecretString {
        let endpoint = self
            .endpoint
            .as_url()
            .join("/authorize")
            .expect("fixture authorization");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let consent = client
            .get(endpoint)
            .query(&[
                ("response_type", "code"),
                ("client_id", FIXTURE_CLIENT_ID),
                ("redirect_uri", redirect.as_str()),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("state", "fixture-state"),
                ("scope", "read"),
            ])
            .send()
            .await
            .expect("consent");
        assert_eq!(consent.status(), reqwest::StatusCode::SEE_OTHER);
        let callback = consent.headers().get(header::LOCATION).expect("callback location");
        let mut callback = url::Url::parse(callback.to_str().expect("callback header")).expect("callback URL");
        assert!(
            callback
                .query_pairs()
                .any(|(key, value)| key == "state" && value == "fixture-state")
        );
        let (_, code) = callback
            .query_pairs()
            .find(|(key, _)| key == "code")
            .expect("authorization code");
        let code = SecretString::new(&code).expect("nonempty code");
        callback.set_query(None);
        assert_eq!(&callback, redirect);
        code
    }
}

#[tokio::test]
#[ignore = "serves the loopback OAuth provider for the process acceptance driver"]
async fn serve_process_oauth_fixture() {
    let listen: std::net::SocketAddr = SystemEnv
        .var("CREDENTIAL_PLATFORM_FIXTURE_BIND")
        .expect("explicit loopback bind")
        .parse()
        .expect("fixture bind address");
    assert!(listen.ip().is_loopback(), "the OAuth fixture must bind loopback");
    let redirect = url::Url::parse(
        &SystemEnv
            .var("CREDENTIAL_PLATFORM_FIXTURE_CALLBACK")
            .expect("registered callback URL"),
    )
    .expect("fixture callback URL");
    let callback_is_loopback = match redirect.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    assert!(
        matches!(redirect.scheme(), "http" | "https")
            && redirect.username().is_empty()
            && redirect.password().is_none()
            && redirect.query().is_none()
            && redirect.fragment().is_none()
            && callback_is_loopback,
        "the registered fixture callback must be a loopback URL without credentials"
    );
    let listener = TcpListener::bind(listen).await.expect("bind OAuth fixture");
    let mut provider = LoopbackRefreshProvider::serve_on(listener, Authorization::Waiting { redirect });
    println!("OAuth fixture listening at {}", provider.endpoint.as_url());
    provider
        .server
        .join_next()
        .await
        .expect("fixture server task")
        .expect("fixture server");
}

pub(crate) const FIXTURE_CLIENT_ID: &str = "fixture-client";
const CODE: &str = "fixture-authorization-code";

#[derive(Deserialize)]
struct AuthorizationQuery {
    client_id: String,
    response_type: String,
    redirect_uri: String,
    state: String,
    code_challenge: String,
    code_challenge_method: String,
    scope: String,
}

async fn authorize(State(state): State<Arc<Mutex<RefreshState>>>, Query(query): Query<AuthorizationQuery>) -> Response {
    let mut state = state.lock().expect("provider authorization state");
    let Authorization::Waiting { redirect } = &state.authorization else {
        return StatusCode::CONFLICT.into_response();
    };
    if query.client_id != FIXTURE_CLIENT_ID
        || query.response_type != "code"
        || query.redirect_uri != redirect.as_str()
        || query.state.is_empty()
        || query.code_challenge_method != "S256"
        || URL_SAFE_NO_PAD.decode(&query.code_challenge).is_err()
        || query.code_challenge.len() != 43
        || query.scope != "read"
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut callback = redirect.clone();
    callback
        .query_pairs_mut()
        .append_pair("code", CODE)
        .append_pair("state", &query.state);
    state.authorization = Authorization::Issued {
        redirect: redirect.clone(),
        challenge: query.code_challenge,
    };
    Redirect::to(callback.as_str()).into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    refresh_token: Option<String>,
    client_id: Option<String>,
    code: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
}

async fn token(
    State(state): State<Arc<Mutex<RefreshState>>>,
    Form(form): Form<TokenForm>,
) -> (StatusCode, Json<Value>) {
    let mut state = state.lock().expect("provider refresh state");
    if form.grant_type == "authorization_code" {
        if let Authorization::Issued { redirect, challenge } = &state.authorization
            && form.client_id.as_deref() == Some(FIXTURE_CLIENT_ID)
            && form.code.as_deref() == Some(CODE)
            && form.redirect_uri.as_deref() == Some(redirect.as_str())
            && form
                .code_verifier
                .is_some_and(|verifier| URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == *challenge)
        {
            state.authorization = Authorization::Active;
            return tokens(state.generation);
        }
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
    }
    state.requests += 1;
    if form.grant_type != "refresh_token" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "unsupported_grant_type"})),
        );
    }
    if !matches!(state.authorization, Authorization::Active)
        || form.refresh_token.as_deref() != Some(format!("fixture-refresh-{}", state.generation).as_str())
    {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
    }
    state.generation += 1;
    tokens(state.generation)
}

fn tokens(generation: u32) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "access_token": format!("fixture-access-{generation}"),
            "token_type": "Bearer",
            "refresh_token": format!("fixture-refresh-{generation}"),
            "expires_in": 60,
            "scope": "read",
        })),
    )
}

async fn resource(State(state): State<Arc<Mutex<RefreshState>>>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let state = state.lock().expect("provider refresh state");
    let expected = format!("Bearer fixture-access-{}", state.generation);
    if !matches!(state.authorization, Authorization::Active)
        || headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(expected.as_str())
    {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_token"})));
    }
    (StatusCode::OK, Json(json!({"account": "fixture-account"})))
}
