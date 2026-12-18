use super::*;
use crate::{
    Gateway,
    auth::TenantAuthority,
    sign_in::{BrowserAccess, SignInConfigError, constants::*, tests::signed_bearer},
};
use a2a_auth_callout::credentials::oidc::JwksOidcVerifier;
use axum::{Json, extract::Query, routing::post};
use axum_server::tls_rustls::RustlsConfig;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use board_runtime::{Store, test_support::Server};
use http::{HeaderValue, header};
use jsonwebtoken::jwk::JwkSet;
use rcgen::PublicKeyData as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::{
    net::{TcpListener, UnixListener},
    task::JoinHandle,
    time::timeout,
};
use trogon_std::env::InMemoryEnv;

const HOST: &str = "board.example.ts.net";
const ORIGIN: &str = "https://board.example.ts.net";
const ISSUER: &str = "https://issuer.example.ts.net";
const TENANT: &str = "example";

#[test]
fn tailscale_requires_explicit_exclusive_configuration() {
    let env = InMemoryEnv::new();
    env.set(TAILSCALE_SOCKET, "/run/tailscaled.sock");
    assert!(BrowserAccess::from_env(&env).is_err());
    for origin in [
        "http://localhost",
        "https://example.org",
        "https://board.example.ts.net:8443",
        "https://example.ts.net/board",
    ] {
        env.set(PUBLIC_URL, origin);
        assert!(BrowserAccess::from_env(&env).is_err());
    }
    env.set(PUBLIC_URL, ORIGIN);
    assert!(matches!(
        BrowserAccess::from_env(&env),
        Ok(BrowserAccess::Tailscale { .. })
    ));
    for (key, value) in [
        (CLIENT_ID, "browser"),
        (CLIENT_SECRET_FILE, "/run/oidc"),
        (TOKEN_AUTH_METHOD, CLIENT_SECRET_POST),
        (BROWSER_TOKEN_ENTRY, LOCAL_DEVELOPMENT),
        (TAILSCALE_SOCKET, "relative"),
    ] {
        env.set(key, value);
        assert_eq!(BrowserAccess::from_env(&env), Err(SignInConfigError::Tailscale));
        env.set(key, "");
    }
}

#[derive(Deserialize)]
struct Lookup {
    addr: IpAddr,
}

async fn who_is(headers: HeaderMap, Query(lookup): Query<Lookup>) -> Result<Json<Value>, StatusCode> {
    if headers[header::HOST] != "local-tailscaled.sock" {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (user, login, tags) = match lookup.addr.to_string().as_str() {
        "100.64.0.1" => (42, "alice", json!(null)),
        "100.64.0.2" => (43, "bob", json!([])),
        "100.64.0.3" => (42, "alice", json!(["tag:machine"])),
        _ => return Err(StatusCode::NOT_FOUND),
    };
    Ok(Json(
        json!({"Node":{"User":user, "Tags":tags}, "UserProfile":{"ID":user,"LoginName":login}}),
    ))
}

async fn permissions(Json(request): Json<Value>) -> Json<Value> {
    let allowed = request["subject"]["object"]["objectId"] == "5b373265cb10dd8782fe1e6b17c66673"
        && matches!(
            request["permission"].as_str(),
            Some("person" | "read" | "create_board" | "post" | "manage")
        );
    Json(json!({"permissionship": if allowed {"PERMISSIONSHIP_HAS_PERMISSION"} else {"PERMISSIONSHIP_NO_PERMISSION"}}))
}

fn forwarded(address: &str, login: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("x-forwarded-host", HOST),
        ("x-forwarded-proto", "https"),
        ("x-forwarded-for", address),
        ("tailscale-user-login", login),
        ("sec-fetch-site", "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_str(value).unwrap());
    }
    headers
}

struct Fixture {
    _server: Server,
    _directory: tempfile::TempDir,
    daemon: tokio::task::AbortHandle,
    base: String,
    app: Router,
}

async fn start() -> Fixture {
    let (fixture, pending) = start_with(Server::start().await, JwkSet { keys: vec![] }).await;
    timeout(Duration::from_secs(10), pending).await.unwrap().unwrap();
    fixture
}

async fn start_with(nats: Server, jwks: JwkSet) -> (Fixture, JoinHandle<()>) {
    let jetstream = nats.jetstream().await;
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("tailscaled.sock");
    let local = UnixListener::bind(&socket).unwrap();
    let daemon =
        tokio::spawn(async move { axum::serve(local, Router::new().route("/localapi/v0/whois", get(who_is))).await });
    let graph = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", graph.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(graph, Router::new().fallback(post(permissions))).await });
    let prepare = |issuer: &str| {
        TailscaleSignIn::prepare(
            PublicUrl::parse(ORIGIN).unwrap(),
            socket.clone(),
            SessionLifetime::default(),
            issuer,
            TENANT,
        )
    };
    for issuer in [
        ORIGIN,
        "https://issuer.different.ts.net",
        "https://localhost/issuer.example.ts.net",
    ] {
        assert!(prepare(issuer).is_err());
    }
    let sign_in = Arc::new(prepare(ISSUER).unwrap());
    let pending = tokio::spawn(sign_in.clone().run(jetstream.clone()));
    let verifier =
        JwksOidcVerifier::with_static_jwks(OidcIssuerUrl::parse(ISSUER).unwrap(), vec!["board".into()], jwks);
    let auth = TenantAuthority::with_verifier(Arc::new(verifier), TENANT, &endpoint, String::from("fixture"))
        .unwrap()
        .with_tailscale_sign_in(sign_in.clone());
    let gateway = Gateway {
        store: Store::open(jetstream).await.unwrap().with_tenant_id(TENANT),
        auth: Arc::new(auth),
    };
    let app = sign_in.mount(gateway.router());
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_url = format!("http://{}", direct.local_addr().unwrap());
    let untrusted = app.clone().layer(axum::Extension(ConnectInfo(
        "192.0.2.1:8080".parse::<SocketAddr>().unwrap(),
    )));
    tokio::spawn(async move { axum::serve(direct, untrusted).await });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for path in [
        "/board",
        SESSION_PATH,
        "/v1/boards",
        "/trogonai.board.v1.BoardService/ListBoards",
    ] {
        let response = client
            .get(format!("{direct_url}{path}"))
            .headers(forwarded("100.64.0.1", "alice"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let direct_bearer = client
        .get(format!("{direct_url}/v1/boards"))
        .headers(forwarded("100.64.0.1", "alice"))
        .bearer_auth("invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(direct_bearer.status(), StatusCode::FORBIDDEN);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let service = app.clone().into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await });
    (
        Fixture {
            _server: nats,
            _directory: directory,
            daemon: daemon.abort_handle(),
            base,
            app,
        },
        pending,
    )
}

#[tokio::test]
async fn tailscale_keeps_bearer_access_while_browser_sessions_recover() {
    let nats = Server::start().await;
    let jetstream = nats.jetstream().await;
    jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: SESSIONS_BUCKET.into(),
            history: 1,
            max_age: Duration::from_secs(60),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(BrowserSessions::open(&jetstream, ORIGIN, TENANT).await.is_err());
    let (jwks, bearer) = signed_bearer(ISSUER, "userid:42");
    let (fixture, pending) = start_with(nats, jwks).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |path: &str| client.get(format!("{}{path}", fixture.base));
    let session = || get(SESSION_PATH).headers(forwarded("100.64.0.1", "alice"));
    let read = || {
        get("/v1/boards")
            .headers(forwarded("100.64.0.1", "alice"))
            .header(COOKIE, format!("{SESSION_COOKIE}=old"))
    };
    assert_eq!(get("/healthz").send().await.unwrap().status(), StatusCode::OK);
    let tagged = get(SESSION_PATH)
        .headers(forwarded("100.64.0.3", "alice"))
        .send()
        .await
        .unwrap();
    assert_eq!(tagged.status(), StatusCode::FORBIDDEN);
    for response in [session().send().await.unwrap(), read().send().await.unwrap()] {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response.headers().get(header::RETRY_AFTER),
            Some(&HeaderValue::from_static("5"))
        );
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!response.headers().contains_key(SET_COOKIE));
    }
    assert_eq!(
        read().bearer_auth(&bearer).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        read().bearer_auth("invalid").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(!pending.is_finished());
    jetstream.delete_key_value(SESSIONS_BUCKET).await.unwrap();
    timeout(Duration::from_secs(10), pending).await.unwrap().unwrap();
    let recovered = session().send().await.unwrap();
    assert_eq!(recovered.status(), StatusCode::OK);
    assert!(recovered.headers().contains_key(SET_COOKIE));
}

#[tokio::test]
async fn tailscale_serve_preserves_memberships_and_checks_the_device_on_every_request() {
    let fixture = start().await;
    let base = &fixture.base;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |path: &str| http.get(format!("{base}{path}"));
    let alice = || forwarded("100.64.0.1", "alice");
    let bob = || forwarded("100.64.0.2", "bob");
    assert_eq!(get("/healthz").send().await.unwrap().status(), StatusCode::OK);
    for path in ["/board", "/auth/session", "/v1/boards", "/board.js"] {
        assert_eq!(get(path).send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    for headers in [
        forwarded("100.64.0.1", "bob"),
        forwarded("100.64.0.3", "alice"),
        forwarded("100.64.0.4", "alice"),
        forwarded("invalid", "alice"),
    ] {
        assert_eq!(
            get(SESSION_PATH).headers(headers).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    for (name, value) in [
        ("tailscale-funnel-request", "?1"),
        ("x-forwarded-for", "100.64.0.1"),
        ("tailscale-user-login", "alice"),
        ("x-forwarded-host", "public.invalid"),
        ("sec-fetch-site", "cross-site"),
    ] {
        assert_eq!(
            get(SESSION_PATH)
                .headers(alice())
                .header(name, value)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = get(SESSION_PATH).headers(alice()).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let set_cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    assert!(set_cookie.contains("Secure; HttpOnly; SameSite=Lax"));
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    let details = response.json::<Value>().await.unwrap();
    assert_eq!(details["issuer"], ORIGIN);
    assert_eq!(details["subject"], "userid:42");
    assert_eq!(details["displayName"], "alice");
    assert!(details["expiresAtMs"].is_u64());
    assert_eq!(details["managedByProxy"], true);
    let read = || get("/v1/boards").headers(alice()).header(COOKIE, &cookie);
    assert_eq!(
        read()
            .header(SESSION_TAG_HEADER, details["sessionTag"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        read().header(SESSION_TAG_HEADER, "old").send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        read().header(AUTHORIZATION, "invalid").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let repeat = get(SESSION_PATH)
        .headers(alice())
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert!(!repeat.headers().contains_key(SET_COOKIE));
    assert_eq!(repeat.json::<Value>().await.unwrap(), details);
    for origin in [None, Some("https://other.invalid")] {
        let mut write = http
            .post(format!("{base}/v1/boards"))
            .headers(alice())
            .header(COOKIE, &cookie);
        if let Some(origin) = origin {
            write = write.header(header::ORIGIN, origin);
        }
        assert_eq!(write.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        get("/v1/boards")
            .headers(bob())
            .header(COOKIE, &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let authorized_origin = http
        .post(format!("{base}/trogonai.board.v1.BoardService/ListBoards"))
        .headers(alice())
        .header(COOKIE, &cookie)
        .header(header::ORIGIN, ORIGIN)
        .header("connect-protocol-version", "1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(authorized_origin.status(), StatusCode::OK);
    let other = get(SESSION_PATH)
        .headers(bob())
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    let other_cookie = other.headers()[SET_COOKIE].to_str().unwrap().split(';').next().unwrap();
    assert_eq!(
        get("/v1/boards")
            .headers(bob())
            .header(COOKIE, other_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    fixture.daemon.abort();
    assert_eq!(read().send().await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Node, Playwright and Chromium"]
async fn tailscale_browser_opens_board_and_inspector_without_an_oidc_prompt() {
    let fixture = start().await;
    trogon_std::tls::install_default_crypto_provider();
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate = rcgen::CertificateParams::new(vec![HOST.into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let tls = RustlsConfig::from_der(vec![certificate.der().to_vec()], key.serialize_der())
        .await
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = axum_server::from_tcp_rustls(listener, tls).unwrap();
    let service = fixture.app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { server.serve(service).await });
    let status = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/tailscale-browser.cjs"))
        .env("BOARD_ENDPOINT", ORIGIN)
        .env("BOARD_TEST_ADDRESS", address.to_string())
        .env(
            "BOARD_TEST_SPKI",
            STANDARD.encode(Sha256::digest(key.subject_public_key_info())),
        )
        .status()
        .unwrap();
    assert!(status.success());
}
