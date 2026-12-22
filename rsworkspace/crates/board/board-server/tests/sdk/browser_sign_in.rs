//! Browser sign-in end to end: Board serves the real sign-in routes against an OIDC IdP running in this process on
//! loopback, and Chromium signs in, reads a board with its session cookie, and signs out.

use super::{Gateway, Store, api, common};
use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier},
};
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use board_server::{
    auth::TenantAuthority,
    sign_in::{
        Backoff, BrowserRoutes, BrowserSignIn, ClientId, ClientSecret, ProviderMetadata, PublicUrl, SessionLifetime,
        SetupError, SignInReadiness, SignInSetup, until_ready,
    },
};
use connectrpc::Protocol;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use ulid::Ulid;

const TENANT: &str = "board-test";
const CLIENT: &str = "board-web";
const BEARER_AUDIENCE: &str = "board";
const SUBJECT: &str = "person-ada";
const DISPLAY_NAME: &str = "ada.lovelace";
const KEY_ID: &str = "browser-sign-in";
const BOARD_NAME: &str = "Sign-in Studio";

/// One authorization the IdP granted and the token endpoint may redeem once.
struct Grant {
    redirect_uri: String,
    nonce: String,
    challenge: String,
}

/// An OIDC provider on loopback. Its authorization endpoint approves every request at once; discovery and the key set
/// answer 503 until `serving` is set, so a test can watch Board wait for it.
struct FakeIdp {
    issuer: String,
    client_secret: String,
    encoding: EncodingKey,
    jwks: JwkSet,
    serving: AtomicBool,
    discovery_requests: AtomicU32,
    grants: Mutex<HashMap<String, Grant>>,
}

impl FakeIdp {
    async fn start() -> anyhow::Result<Arc<Self>> {
        let private = RsaPrivateKey::new(&mut OsRng, 2048)?;
        let public = private.to_public_key();
        let jwks = serde_json::from_value(json!({"keys":[{
            "kty":"RSA","alg":"RS256","kid":KEY_ID,"use":"sig","key_ops":["verify"],
            "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
        }]}))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let idp = Arc::new(Self {
            issuer: format!("http://{}", listener.local_addr()?),
            // Minted per run so no credential lives in the repository.
            client_secret: format!("secret-{}", Ulid::generate()),
            encoding: EncodingKey::from_rsa_der(private.to_pkcs1_der()?.as_bytes()),
            jwks,
            serving: AtomicBool::new(false),
            discovery_requests: AtomicU32::new(0),
            grants: Mutex::new(HashMap::new()),
        });
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(key_set))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .with_state(idp.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(idp)
    }

    fn issuer(&self) -> OidcIssuerUrl {
        OidcIssuerUrl::loopback_for_test(self.issuer.clone())
    }

    fn mint(&self, claims: Value) -> anyhow::Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let mut claims = claims.as_object().context("claims must be an object")?.clone();
        claims.insert("iss".into(), json!(self.issuer));
        claims.insert("sub".into(), json!(SUBJECT));
        claims.insert("iat".into(), json!(now));
        claims.insert("exp".into(), json!(now + 300));
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(KEY_ID.into());
        Ok(encode(&header, &claims, &self.encoding)?)
    }
}

fn unavailable() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

fn oauth_error(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response()
}

async fn discovery(State(idp): State<Arc<FakeIdp>>) -> Response {
    idp.discovery_requests.fetch_add(1, Ordering::SeqCst);
    if !idp.serving.load(Ordering::SeqCst) {
        return unavailable();
    }
    let issuer = &idp.issuer;
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
        "scopes_supported": ["openid", "profile", "email"],
    }))
    .into_response()
}

async fn key_set(State(idp): State<Arc<FakeIdp>>) -> Response {
    if !idp.serving.load(Ordering::SeqCst) {
        return unavailable();
    }
    Json(idp.jwks.clone()).into_response()
}

/// Approves the request without a login page and sends the browser back with a fresh code.
async fn authorize(State(idp): State<Arc<FakeIdp>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let param = |name: &str| query.get(name).filter(|value| !value.is_empty()).cloned();
    let (Some(redirect_uri), Some(state), Some(nonce), Some(challenge)) = (
        param("redirect_uri"),
        param("state"),
        param("nonce"),
        param("code_challenge"),
    ) else {
        return oauth_error("invalid_request");
    };
    if param("response_type").as_deref() != Some("code")
        || param("client_id").as_deref() != Some(CLIENT)
        || param("code_challenge_method").as_deref() != Some("S256")
        || !param("scope").is_some_and(|scope| scope.split(' ').any(|scope| scope == "openid"))
    {
        return oauth_error("invalid_request");
    }
    let Ok(mut location) = url::Url::parse(&redirect_uri) else {
        return oauth_error("invalid_request");
    };
    let code = Ulid::generate().to_string();
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &state);
    if let Ok(mut grants) = idp.grants.lock() {
        grants.insert(
            code,
            Grant {
                redirect_uri,
                nonce,
                challenge,
            },
        );
    }
    match HeaderValue::from_str(location.as_str()) {
        Ok(location) => (StatusCode::FOUND, [(header::LOCATION, location)]).into_response(),
        Err(_) => oauth_error("invalid_request"),
    }
}

/// Redeems a code once, for the client that authenticates with its secret and proves the PKCE verifier.
async fn token(State(idp): State<Arc<FakeIdp>>, headers: HeaderMap, body: String) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let encoded = |value: &str| url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
    let basic = format!(
        "Basic {}",
        STANDARD.encode(format!("{}:{}", encoded(CLIENT), encoded(&idp.client_secret)))
    );
    if headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()) != Some(basic.as_str()) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_client"}))).into_response();
    }
    let grant = form.get("code").and_then(|code| idp.grants.lock().ok()?.remove(code));
    let Some(grant) = grant else {
        return oauth_error("invalid_grant");
    };
    let verifier = form.get("code_verifier").map(String::as_str).unwrap_or_default();
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri") != Some(&grant.redirect_uri)
        || URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != grant.challenge
    {
        return oauth_error("invalid_grant");
    }
    let id_token = idp.mint(json!({
        "aud": CLIENT,
        "azp": CLIENT,
        "nonce": grant.nonce,
        "preferred_username": DISPLAY_NAME,
    }));
    let access_token = idp.mint(json!({"aud": BEARER_AUDIENCE}));
    match (id_token, access_token) {
        (Ok(id_token), Ok(access_token)) => Json(json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": 300,
            "id_token": id_token,
        }))
        .into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A SpiceDB that makes `member` a person in the tenant with every board permission and knows nobody else.
async fn fake_spicedb(member: String) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = Router::new().route(
        "/v1/permissions/check",
        post(move |Json(check): Json<Value>| async move {
            let granted =
                check["subject"]["object"]["objectId"] == member.as_str() && check["permission"] != "workload";
            let permissionship = if granted {
                "PERMISSIONSHIP_HAS_PERMISSION"
            } else {
                "PERMISSIONSHIP_NO_PERMISSION"
            };
            Json(json!({"permissionship": permissionship}))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(endpoint)
}

/// Polls `check` every 50 ms until it holds or `deadline` passes.
async fn eventually<F, Fut>(deadline: Duration, what: &str, mut check: F) -> anyhow::Result<()>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<bool>>,
{
    tokio::time::timeout(deadline, async {
        loop {
            if check().await? {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .with_context(|| format!("timed out waiting until {what}"))?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn oidc_sign_in_in_chromium() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    store.provision_starter_definitions().await?;
    let idp = FakeIdp::start().await?;

    // The person signs in through the browser; the same person creates the board with a bearer, so the board is
    // readable only if the session resolves to the bearer's identity.
    let tenant = AudienceAccount::try_new(TENANT)?;
    let bearers = Arc::new(JwksOidcVerifier::with_static_jwks(
        idp.issuer(),
        vec![BEARER_AUDIENCE.into()],
        idp.jwks.clone(),
    ));
    let bearer = idp.mint(json!({"aud": BEARER_AUDIENCE}))?;
    let caller_id = bearers
        .verify(&BearerToken::new(bearer.as_str()), &tenant)
        .await?
        .claims()
        .caller_id
        .as_str()
        .to_owned();
    let spicedb = fake_spicedb(caller_id).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let public_url = PublicUrl::parse(&endpoint)?;
    let readiness = SignInReadiness::pending(public_url.clone());
    let authority = TenantAuthority::with_verifier(bearers, TENANT, &spicedb, "graph-token".into())?
        .with_browser_sign_in(readiness.clone());
    let gateway = Gateway {
        store,
        auth: Arc::new(authority),
    };
    let router = BrowserRoutes::SignIn(readiness.clone()).mount(gateway.router(), None, &super::dashboard_features());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });

    // What `PreparedSignIn::connect` does, against the loopback issuer that only tests may use: discover the IdP,
    // load its key set once, then open the session buckets.
    let setup = {
        let (idp, js, readiness, public_url) = (idp.clone(), js.clone(), readiness.clone(), public_url.clone());
        tokio::spawn(async move {
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("sign-in HTTP client");
            let backoff = Backoff {
                initial: Duration::from_millis(50),
                ceiling: Duration::from_millis(200),
            };
            until_ready(&readiness, backoff, || async {
                let provider = ProviderMetadata::discover(&http, &idp.issuer(), None).await?;
                let id_tokens = JwksOidcVerifier::discover(idp.issuer(), vec![CLIENT.into()])
                    .await
                    .map_err(|error| SetupError::Transient(error.into()))?;
                id_tokens
                    .check_keys()
                    .await
                    .map_err(|error| SetupError::Transient(error.into()))?;
                BrowserSignIn::open(
                    &js,
                    SignInSetup {
                        public_url: public_url.clone(),
                        client_id: ClientId::parse(CLIENT).expect("client id"),
                        client_secret: ClientSecret::parse(&idp.client_secret).expect("client secret"),
                        session_lifetime: SessionLifetime::default(),
                        issuer: idp.issuer(),
                        provider,
                        id_tokens: Arc::new(id_tokens),
                        tenant: AudienceAccount::try_new(TENANT).expect("tenant"),
                        http: http.clone(),
                    },
                )
                .await
                .map_err(SetupError::Transient)
            })
            .await;
        })
    };

    // Until the IdP answers, every sign-in route says so and asks the browser to come back.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    eventually(Duration::from_secs(10), "Board asks the IdP for discovery", || async {
        Ok(idp.discovery_requests.load(Ordering::SeqCst) >= 1)
    })
    .await?;
    for path in ["/auth/login", "/auth/session", "/auth/callback?code=c&state=s"] {
        let response = http.get(format!("{endpoint}{path}")).send().await?;
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{path} while pending"
        );
        assert_eq!(response.headers()[header::RETRY_AFTER], "5", "{path} while pending");
    }
    assert!(
        readiness.get().is_none(),
        "sign-in must stay pending while the IdP is down"
    );

    idp.serving.store(true, Ordering::SeqCst);
    eventually(Duration::from_secs(10), "sign-in is ready", || async {
        let status = http.get(format!("{endpoint}/auth/session")).send().await?.status();
        Ok(status == StatusCode::UNAUTHORIZED)
    })
    .await?;
    setup.await?;

    let client = board_client::connect(&endpoint, Protocol::Connect, Some(&bearer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName(BOARD_NAME.into())),
            ..Default::default()
        })
        .await?;

    let output = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/browser-sign-in.mjs"))
        .env("BOARD_ENDPOINT", &endpoint)
        .env("BOARD_ID", &board)
        .env("BOARD_NAME", BOARD_NAME)
        .env("BOARD_TEST_ISSUER", &idp.issuer)
        .env("BOARD_TEST_DISPLAY_NAME", DISPLAY_NAME)
        .stderr(Stdio::inherit())
        .output()?;
    ensure!(output.status.success(), "browser sign-in workflow failed");

    // The script reports the cookie it signed out with; the session it named is gone from the store, not just
    // refused at the door.
    let report: Value = serde_json::from_slice(&output.stdout).context("browser sign-in report")?;
    let mut cookie = HeaderMap::new();
    cookie.insert(
        header::COOKIE,
        HeaderValue::from_str(report["signedOutCookie"].as_str().context("signed out cookie")?)?,
    );
    let session = board_server::sign_in::session_id(&cookie).context("signed out session id")?;
    let sessions = readiness.sessions().context("ready session store")?;
    assert_eq!(sessions.resolve(&session).await?, None);

    server.abort();
    Ok(())
}
