use super::*;
use axum::{body::Body, http::Request};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use local_stack_tests::rotated_access;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::json;
use std::{
    net::Ipv4Addr,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Child,
};
use tower::ServiceExt;
use url::Url;

#[path = "disconnect_tests.rs"]
mod disconnect_tests;
#[path = "../../src/console/oidc/tests/browser_tests/oauth_tests/local_stack_tests/issuer.rs"]
mod issuer;
#[path = "recovery_tests.rs"]
mod recovery_tests;

struct Issuer {
    signing_key: RsaPrivateKey,
}
impl Issuer {
    async fn new() -> Self {
        Self {
            signing_key: RsaPrivateKey::new(&mut OsRng, 2048).unwrap(),
        }
    }
}
fn claims(issuer: &str, now: u64) -> Value {
    json!({"iss":issuer,"iat":now,"exp":now+600})
}
fn signed_login(issuer: &Issuer, _: &str, _: &str) -> ((), Value) {
    let key = &issuer.signing_key;
    (
        (),
        json!({"keys":[{"kid":"test","kty":"RSA","alg":"RS256","use":"sig",
        "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())}]}),
    )
}

async fn start_web(home: &Path, port: u16, root: &str) -> Child {
    let mut child = Command::new("node")
        .current_dir(console())
        .arg("src/server/start-local-oauth.ts")
        .args(["--dashboard-config", "src/server/testing/dashboard.toml"])
        .env("HOME", home)
        .env("CAROOT", root)
        .env("TROGONAI_LOCAL_CONSOLE_PORT", port.to_string())
        .env_remove("OTEL_EXPORTER_OTLP_ENDPOINT")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        lines
            .next_line()
            .await
            .unwrap()
            .is_some_and(|l| l.starts_with("Local managed Console"))
    );
    assert!(lines.next_line().await.unwrap().is_some());
    child
}

fn cookie(reply: &reqwest::Response) -> String {
    reply.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn enrollment(router: Router, browser: &str, body: &str) -> Response {
    let request = Request::post("/auth/chatgpt/connect")
        .header(header::COOKIE, browser)
        .body(Body::from(body.to_owned()))
        .unwrap();
    router.oneshot(request).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao, mkcert and a built local Console"]
async fn managed_console_restart() {
    trogon_std::tls::install_default_crypto_provider();
    Box::pin(exercise()).await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn a_disconnect_finishes_after_its_caller_gives_up() {
    trogon_std::tls::install_default_crypto_provider();
    let home = tempfile::Builder::new().prefix("host").tempdir_in("/tmp").unwrap();
    let (_issuer, provider, task) = issuer::Provider::start().await;
    let host = Host::start(home.path().to_owned(), 8443, provider, true).await.unwrap();
    let status = Request::post("/auth/chatgpt/status")
        .body(Body::from("slot=personal"))
        .unwrap();
    let initial = host.router().oneshot(status).await.unwrap();
    let browser = initial.headers()[header::SET_COOKIE].to_str().unwrap();
    let disconnect = Request::post("/auth/chatgpt/disconnect")
        .header(header::COOKIE, browser.split(';').next().unwrap())
        .body(Body::from("slot=personal&connectionId=none"))
        .unwrap();
    let (_, entry) = host.entries().await.pop().unwrap();

    // Hold the session, so the disconnect is waiting when its caller leaves.
    // Clearing this expired sign-in shows that the request still ran.
    let mut session = entry.lock().await;
    session.pending = Some(Pending {
        index: 0,
        deadline: Instant::now(),
        flow: Flow::Router {
            state: String::new(),
            verifier: Zeroizing::default(),
        },
    });
    let idle = Arc::strong_count(&entry);
    let mut request = Box::pin(host.router().oneshot(disconnect));
    while Arc::strong_count(&entry) == idle {
        assert!(futures_util::poll!(&mut request).is_pending());
        tokio::task::yield_now().await;
    }
    drop(request);
    drop(session);

    // The lock is fair: a request that is still running gets it first.
    assert!(entry.lock().await.pending.is_none());
    task.abort();
}

async fn exercise() {
    let home = tempfile::Builder::new().prefix("host").tempdir_in("/tmp").unwrap();
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (issuer, provider, task) = issuer::Provider::start().await;
    let host = Host::start(home.path().to_owned(), port, provider, true).await.unwrap();
    let (socket, _) = listen(home.path(), port).await.unwrap();
    assert!(listen(home.path(), port).await.is_err());
    let app = host.router();
    for op in ["models", "test"] {
        let request = Request::post(format!("/auth/chatgpt/{op}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), Code::CONFLICT);
        assert!(response.headers().get("x-trogonai-upstream").is_none());
    }
    for op in ["/unlock", "/expire", "/auth/chatgpt/unlock"] {
        let request = Request::post(op).body(Body::empty()).unwrap();
        assert!(!app.clone().oneshot(request).await.unwrap().status().is_success());
    }
    let serving = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    // Keep an owner outside the assertions. An aborted server must release its
    // test containers while Tokio is still driving I/O, even on test failure.
    use futures_util::FutureExt as _;
    let result = std::panic::AssertUnwindSafe(check_restart(home.path(), port, &host, &issuer))
        .catch_unwind()
        .await;
    serving.abort();
    let _ = serving.await;
    host.shutdown().await;
    task.abort();
    let _ = task.await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn check_restart(home: &Path, port: u16, host: &Arc<Host>, issuer: &issuer::Provider) {
    let root = Command::new("mkcert").arg("-CAROOT").output().await.unwrap();
    assert!(root.status.success());
    let root = String::from_utf8(root.stdout).unwrap();
    let ca = std::fs::read(Path::new(root.trim()).join("rootCA.pem")).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve("localhost", (Ipv4Addr::LOCALHOST, port).into())
        .timeout(Duration::from_secs(90))
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .build()
        .unwrap();
    let origin = &host.origin;
    let post = |path: &str, cookie: &str, body: &str| {
        client
            .post(format!("{origin}/auth/{path}"))
            .header(header::ORIGIN, origin)
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.to_owned())
    };
    let mut web = start_web(home, port, root.trim()).await;
    let status = |cookie: &str| post("chatgpt/status", cookie, "slot=personal");
    let initial = status("").send().await.unwrap();
    assert_eq!(initial.status(), Code::OK);
    let owner = cookie(&initial);
    assert_eq!(initial.json::<Value>().await.unwrap()["intent"], "register");
    let other = cookie(&status("").send().await.unwrap());
    let connect = "slot=personal&intent=register&deployment=trogonai.local";
    for invalid in [
        "slot=personal&intent=register&deployment=other.local",
        "slot=personal&intent=reconnect&deployment=trogonai.local",
    ] {
        assert_eq!(
            post("chatgpt/connect", &owner, invalid).send().await.unwrap().status(),
            Code::CONFLICT
        );
    }
    // Only the backend sees the simulated issuer. The HTTPS bridge pins the live provider.
    let start = enrollment(host.router(), &owner, connect).await;
    assert_eq!(start.status(), Code::SEE_OTHER);
    assert_eq!(
        enrollment(host.router(), &other, connect).await.status(),
        Code::CONFLICT
    );
    let mut url = start.headers()[header::LOCATION].to_str().unwrap().to_owned();
    for _ in 0..2 {
        assert!(url.starts_with("http://127.0.0.1:"));
        let reply = client
            .get(&url)
            .send()
            .await
            .unwrap_or_else(|_| panic!("loopback callback failed"));
        assert_eq!(reply.status(), Code::SEE_OTHER);
        url = reply.headers()[header::LOCATION].to_str().unwrap().to_owned();
    }
    assert!(url.starts_with(&format!("{origin}/auth/provider/callback?receipt=")));
    for (browser, expected) in [
        (&other, Code::BAD_REQUEST),
        (&owner, Code::SEE_OTHER),
        (&owner, Code::BAD_REQUEST),
    ] {
        let reply = client
            .get(&url)
            .header(header::COOKIE, browser)
            .send()
            .await
            .unwrap_or_else(|_| panic!("receipt failed"));
        assert_eq!(reply.status(), expected);
    }
    let active = status(&owner).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(active["state"], "active", "error {}", active["error"]);
    assert_eq!(
        active["models"],
        json!(["gpt-6"]),
        "model error {}",
        active["modelError"]
    );
    let id = active["connectionId"].as_str().unwrap();
    issuer.check(1, 1);
    let account = format!("slot=personal&connectionId={id}");
    let history = post("chatgpt/ledger", &owner, &account).send().await.unwrap();
    assert_eq!(history.status(), Code::OK);
    let page = history.json::<Value>().await.unwrap();
    assert!(page["total"].as_u64().unwrap() > 10);
    assert!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["operation"] == "models")
    );
    assert_eq!(
        post("chatgpt/ledger", &other, &account).send().await.unwrap().status(),
        Code::CONFLICT
    );
    issuer.check(1, 1);
    let body = format!("{account}&model=gpt-6&prompt=hello");
    assert_eq!(
        post("chatgpt/test", &other, &body).send().await.unwrap().status(),
        Code::CONFLICT
    );
    let work = post("chatgpt/status", &owner, "slot=work")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(work["intent"], "register");
    let router = cookie(&post("provider/status", "", "").send().await.unwrap());
    let start = post("provider/connect", &router, "slot=work").send().await.unwrap();
    assert_eq!(start.status(), Code::SEE_OTHER);
    let url = Url::parse(start.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("openrouter.ai"));
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
    let finish = |state: &str| {
        client
            .get(format!("{origin}/auth/provider/callback?state={state}&code=simulated"))
            .header(header::COOKIE, &router)
    };
    assert_eq!(finish("wrong").send().await.unwrap().status(), constants::BAD);
    assert_eq!(
        finish(&state)
            .send()
            .await
            .unwrap_or_else(|_| panic!("router callback failed"))
            .status(),
        Code::SEE_OTHER
    );
    let router_status = || post("provider/status", &router, "slot=work");
    let connected = router_status().send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(connected["state"], "active", "router error {}", connected["localError"]);
    web.kill().await.unwrap();
    web = start_web(home, port, root.trim()).await;
    let resumed = status(&owner).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(resumed["state"], "active");
    assert!(resumed["connectionId"] == id);
    assert_eq!(resumed["models"], json!(["gpt-6"]));
    assert!(router_status().send().await.unwrap().json::<Value>().await.unwrap() == connected);
    let answer = post("chatgpt/test", &owner, &body)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(answer["text"], "ready", "test error {}", answer["error"]);
    issuer.check(1, 1);
    let key_id = connected["connectionId"].as_str().unwrap();
    let revision = connected["revision"].as_str().unwrap();
    assert_ne!(revision, "1");
    for (revision, expected) in [("1", Code::CONFLICT), (revision, Code::NO_CONTENT)] {
        let form = format!("slot=work&connectionId={key_id}&revision={revision}");
        assert_eq!(
            post("provider/disconnect", &router, &form)
                .send()
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    assert_eq!(
        post("chatgpt/disconnect", &owner, &account)
            .send()
            .await
            .unwrap()
            .status(),
        Code::NO_CONTENT
    );
    assert_eq!(
        status(&owner).send().await.unwrap().json::<Value>().await.unwrap()["intent"],
        "reconnect"
    );
    assert_eq!(
        post("chatgpt/test", &owner, &body).send().await.unwrap().status(),
        Code::CONFLICT
    );
    assert_eq!(
        enrollment(host.router(), &owner, connect).await.status(),
        Code::CONFLICT
    );
    let reconnect = "slot=personal&intent=reconnect&deployment=trogonai.local";
    let start = enrollment(host.router(), &owner, reconnect).await;
    assert_eq!(start.status(), Code::SEE_OTHER);
    let location = Url::parse(start.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let params: HashMap<_, _> = location.query_pairs().collect();
    assert!(params["client_id"] == "registered-client");
    assert!(!params.contains_key("agent_name_hint"));
    let denied = client
        .get(params["redirect_uri"].as_ref())
        .query(&[
            ("state", params["state"].as_ref()),
            ("error", "3p_login_workspace_scope_denied"),
        ])
        .send()
        .await
        .unwrap_or_else(|_| panic!("refusal failed"));
    assert_eq!(denied.status(), Code::SEE_OTHER);
    let receipt = denied.headers()[header::LOCATION].to_str().unwrap();
    let back = client
        .get(receipt)
        .header(header::COOKIE, &owner)
        .send()
        .await
        .unwrap_or_else(|_| panic!("return failed"));
    assert_eq!(back.status(), Code::SEE_OTHER);
    let next = status(&owner).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(next["intent"], "reconnect");
    assert_eq!(next["error"], "workspace");
    assert_eq!(next["traces"][0]["error"], "workspace");
    issuer.check(1, 1);
    web.kill().await.unwrap();
}

// Only the acceptance image contains the simulated provider. Its driver
// retains the browser cookies in memory while Compose recreates the stack.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "entry point for check:provider-demo"]
async fn compose_server() {
    assert!(compose());
    assert_eq!(std::env::var("PROVIDER_DEMO_ACCEPTANCE").as_deref(), Ok("isolated"));
    trogon_std::tls::install_default_crypto_provider();
    // The issuer origin is part of the registration key. Container recreation
    // must keep this isolated, unpublished endpoint stable, just like production.
    let (_issuer, provider, _listener) = issuer::Provider::start_on(19443).await;
    serve(provider, true).await.expect("serve isolated demo");
}
