use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener as TokioTcpListener;
use tokio::task::JoinSet;
use trogon_std::SecretString;
use url::{Host, Url};
use uuid::Uuid;

use super::process::{ManagedProcess, ManagedProcessSpec};
use super::{FixtureResult, FixtureWorkspace, fixture_error};

const CLIENT_ID: &str = "fixture-client";
const SCOPE: &str = "read";
pub(super) const OAUTH_BIND_ENV: &str = "TROGON_NATIVE_ACCEPTANCE_OAUTH_BIND";
pub(super) const OAUTH_CALLBACK_ENV: &str = "TROGON_NATIVE_ACCEPTANCE_OAUTH_CALLBACK";
pub(super) const OAUTH_GUARD_ENV: &str = "TROGON_NATIVE_ACCEPTANCE_OAUTH_PROCESS";

pub enum OAuthProviderLaunch {
    CurrentTestBinary {
        callback: Url,
    },
    Process {
        spec: ManagedProcessSpec,
        bind: SocketAddr,
        callback: Url,
    },
}

impl OAuthProviderLaunch {
    pub fn current_test_process(bind: SocketAddr, callback: Url) -> FixtureResult<Self> {
        Ok(Self::Process {
            spec: current_test_spec(bind, callback.clone())?,
            bind,
            callback,
        })
    }
}

pub fn parent_fixture_launch(test_binary: impl Into<PathBuf>, bind: SocketAddr, callback: Url) -> OAuthProviderLaunch {
    let spec = ManagedProcessSpec::new(test_binary)
        .arg("--ignored")
        .arg("--nocapture")
        .arg("serve_process_oauth_fixture")
        .arg("--test-threads=1")
        .env("CREDENTIAL_PLATFORM_FIXTURE_BIND", bind.to_string())
        .env("CREDENTIAL_PLATFORM_FIXTURE_CALLBACK", callback.as_str());
    OAuthProviderLaunch::Process { spec, bind, callback }
}

pub struct OAuthProviderProcess {
    process: ManagedProcess,
    pub bind: SocketAddr,
    pub callback: Url,
    pub token_endpoint: Url,
    pub authorization_endpoint: Url,
    pub resource_endpoint: Url,
}

impl OAuthProviderProcess {
    pub async fn start(launch: OAuthProviderLaunch, workspace: &FixtureWorkspace) -> FixtureResult<Self> {
        let (spec, bind, callback) = match launch {
            OAuthProviderLaunch::CurrentTestBinary { callback } => {
                let bind = loopback_address()?;
                let spec = current_test_spec(bind, callback.clone())?;
                (spec, bind, callback)
            }
            OAuthProviderLaunch::Process { spec, bind, callback } => {
                if !bind.ip().is_loopback() {
                    return Err(fixture_error("the OAuth fixture must bind a loopback address"));
                }
                (spec, bind, callback)
            }
        };
        validate_callback(&callback)?;
        let mut process = ManagedProcess::spawn(spec, workspace, "oauth-provider")?;
        process
            .wait_for_tcp(&bind.to_string(), std::time::Duration::from_secs(10))
            .await?;
        let base = Url::parse(&format!("http://{bind}"))?;
        Ok(Self {
            process,
            bind,
            callback,
            token_endpoint: base.join("token")?,
            authorization_endpoint: base.join("authorize")?,
            resource_endpoint: base.join("resource")?,
        })
    }

    pub fn log_paths(&self) -> (&Path, &Path) {
        (&self.process.stdout, &self.process.stderr)
    }

    pub fn process_id(&self) -> Option<u32> {
        self.process.id()
    }

    pub async fn verify_ready(&self) -> FixtureResult<()> {
        tokio::net::TcpStream::connect(self.bind).await?;
        Ok(())
    }

    pub async fn verify_protocol(&self) -> FixtureResult<()> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .build()?;
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let state = format!("fixture-state-{}", Uuid::new_v4().simple());
        let code = request_code(&client, &self.authorization_endpoint, &self.callback, &state, &verifier).await?;
        let first = exchange_code(&client, &self.token_endpoint, &self.callback, &code, &verifier).await?;
        read_resource(&client, &self.resource_endpoint, &first.access_token, StatusCode::OK).await?;
        let second = refresh(&client, &self.token_endpoint, &first.refresh_token).await?;
        read_resource(
            &client,
            &self.resource_endpoint,
            &first.access_token,
            StatusCode::UNAUTHORIZED,
        )
        .await?;
        read_resource(&client, &self.resource_endpoint, &second.access_token, StatusCode::OK).await?;
        expect_refresh_refusal(&client, &self.token_endpoint, &first.refresh_token).await?;
        Ok(())
    }
}

struct TokenPair {
    access_token: SecretString,
    refresh_token: SecretString,
}

async fn request_code(
    client: &reqwest::Client,
    endpoint: &Url,
    redirect: &Url,
    state: &str,
    verifier: &str,
) -> FixtureResult<SecretString> {
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let response = client
        .get(endpoint.clone())
        .query(&[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state),
            ("scope", SCOPE),
        ])
        .send()
        .await?;
    if response.status() != StatusCode::SEE_OTHER {
        return Err(fixture_error("the OAuth fixture refused the authorization request"));
    }
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| fixture_error("the OAuth fixture returned no callback"))?;
    let callback = Url::parse(location)?;
    if callback
        .query_pairs()
        .any(|(key, value)| key == "state" && value == state)
    {
        let code = callback
            .query_pairs()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.into_owned())
            .ok_or_else(|| fixture_error("the OAuth fixture returned no authorization code"))?;
        return Ok(SecretString::new(code)?);
    }
    Err(fixture_error("the OAuth fixture returned a mismatched state"))
}

async fn exchange_code(
    client: &reqwest::Client,
    endpoint: &Url,
    redirect: &Url,
    code: &SecretString,
    verifier: &str,
) -> FixtureResult<TokenPair> {
    let response = client
        .post(endpoint.clone())
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", code.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier),
        ])
        .send()
        .await?;
    token_pair(response).await
}

async fn refresh(client: &reqwest::Client, endpoint: &Url, refresh_token: &SecretString) -> FixtureResult<TokenPair> {
    let response = client
        .post(endpoint.clone())
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .await?;
    token_pair(response).await
}

async fn token_pair(response: reqwest::Response) -> FixtureResult<TokenPair> {
    if response.status() != StatusCode::OK {
        return Err(fixture_error("the OAuth fixture refused the token request"));
    }
    let body: Value = response.json().await?;
    Ok(TokenPair {
        access_token: SecretString::new(required_string(&body, "/access_token")?)?,
        refresh_token: SecretString::new(required_string(&body, "/refresh_token")?)?,
    })
}

async fn read_resource(
    client: &reqwest::Client,
    endpoint: &Url,
    token: &SecretString,
    expected: StatusCode,
) -> FixtureResult<()> {
    let response = client.get(endpoint.clone()).bearer_auth(token.as_str()).send().await?;
    if response.status() != expected {
        return Err(fixture_error(format!(
            "the OAuth resource returned {}, expected {expected}",
            response.status()
        )));
    }
    Ok(())
}

async fn expect_refresh_refusal(
    client: &reqwest::Client,
    endpoint: &Url,
    refresh_token: &SecretString,
) -> FixtureResult<()> {
    let response = client
        .post(endpoint.clone())
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", refresh_token.as_str()),
        ])
        .send()
        .await?;
    if response.status() != StatusCode::BAD_REQUEST {
        return Err(fixture_error("the OAuth fixture accepted a replayed refresh token"));
    }
    Ok(())
}

fn required_string<'a>(value: &'a Value, pointer: &str) -> FixtureResult<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| fixture_error(format!("OAuth fixture response is missing {pointer}")))
}

fn loopback_address() -> FixtureResult<SocketAddr> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?)
}

fn current_test_spec(bind: SocketAddr, callback: Url) -> FixtureResult<ManagedProcessSpec> {
    Ok(ManagedProcessSpec::new(std::env::current_exe()?)
        .arg("--ignored")
        .arg("--nocapture")
        .arg("__trogon_native_acceptance_oauth_fixture_process")
        .arg("--test-threads=1")
        .env(OAUTH_BIND_ENV, bind.to_string())
        .env(OAUTH_CALLBACK_ENV, callback.as_str())
        .env(OAUTH_GUARD_ENV, "1"))
}

fn validate_callback(callback: &Url) -> FixtureResult<()> {
    let loopback = match callback.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    if !matches!(callback.scheme(), "http" | "https")
        || !callback.username().is_empty()
        || callback.password().is_some()
        || callback.query().is_some()
        || callback.fragment().is_some()
        || !loopback
    {
        return Err(fixture_error(
            "the OAuth fixture callback must be a loopback URL without credentials or a query",
        ));
    }
    Ok(())
}

struct FixtureOAuth {
    _server: JoinSet<()>,
}

struct OAuthState {
    callback: Url,
    code: String,
    access_token: String,
    refresh_token: String,
    phase: AuthorizationPhase,
}

enum AuthorizationPhase {
    Waiting,
    Issued { challenge: String },
    Active,
}

impl FixtureOAuth {
    async fn start(listener: TokioTcpListener, callback: Url) -> FixtureResult<Self> {
        let state = Arc::new(Mutex::new(OAuthState {
            callback,
            code: random_secret("fixture-code"),
            access_token: random_secret("fixture-access"),
            refresh_token: random_secret("fixture-refresh"),
            phase: AuthorizationPhase::Waiting,
        }));
        let app = Router::new()
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/resource", get(resource))
            .with_state(Arc::clone(&state));
        let mut server = JoinSet::new();
        server.spawn(async move { axum::serve(listener, app).await.expect("serve OAuth fixture") });
        Ok(Self { _server: server })
    }
}

fn random_secret(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4().simple())
}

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

async fn authorize(State(state): State<Arc<Mutex<OAuthState>>>, Query(query): Query<AuthorizationQuery>) -> Response {
    let mut state = state.lock().expect("OAuth fixture state");
    if !matches!(state.phase, AuthorizationPhase::Waiting)
        || query.client_id != CLIENT_ID
        || query.response_type != "code"
        || query.redirect_uri != state.callback.as_str()
        || query.state.is_empty()
        || query.code_challenge_method != "S256"
        || URL_SAFE_NO_PAD.decode(&query.code_challenge).is_err()
        || query.code_challenge.len() != 43
        || query.scope != SCOPE
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut callback = state.callback.clone();
    callback
        .query_pairs_mut()
        .append_pair("code", &state.code)
        .append_pair("state", &query.state);
    state.phase = AuthorizationPhase::Issued {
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

async fn token(State(state): State<Arc<Mutex<OAuthState>>>, Form(form): Form<TokenForm>) -> (StatusCode, Json<Value>) {
    let mut state = state.lock().expect("OAuth fixture state");
    if form.grant_type == "authorization_code" {
        let AuthorizationPhase::Issued { challenge } = &state.phase else {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
        };
        if form.client_id.as_deref() != Some(CLIENT_ID)
            || form.code.as_deref() != Some(state.code.as_str())
            || form.redirect_uri.as_deref() != Some(state.callback.as_str())
            || form
                .code_verifier
                .is_some_and(|verifier| URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != *challenge)
        {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
        }
        state.phase = AuthorizationPhase::Active;
        return token_response(&state);
    }
    if form.grant_type != "refresh_token"
        || !matches!(state.phase, AuthorizationPhase::Active)
        || form.refresh_token.as_deref() != Some(state.refresh_token.as_str())
    {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})));
    }
    state.access_token = random_secret("fixture-access");
    state.refresh_token = random_secret("fixture-refresh");
    token_response(&state)
}

fn token_response(state: &OAuthState) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "access_token": state.access_token,
            "token_type": "Bearer",
            "refresh_token": state.refresh_token,
            "expires_in": 300,
            "scope": SCOPE,
        })),
    )
}

async fn resource(State(state): State<Arc<Mutex<OAuthState>>>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    let state = state.lock().expect("OAuth fixture state");
    let expected = format!("Bearer {}", state.access_token);
    if !matches!(state.phase, AuthorizationPhase::Active)
        || headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(expected.as_str())
    {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_token"})));
    }
    (StatusCode::OK, Json(json!({"account": "fixture-account"})))
}

pub(super) async fn serve_fixture_process(bind: SocketAddr, callback: Url) {
    let listener = TokioTcpListener::bind(bind).await.expect("bind OAuth fixture");
    let _fixture = FixtureOAuth::start(listener, callback)
        .await
        .expect("start OAuth fixture");
    std::future::pending::<()>().await;
}
