//! Exercise the Console's request boundary with real broker history and local OAuth and HTTP peers.
use super::*;
use issuer::RefreshError;
use local_gateway_tests::{Recovery, RequestError};
use testcontainers_modules::testcontainers::core::client::docker_client_instance;
use trogon_model_access::provider_connection::validation::session::responses_invocation_id;
use trogon_nats::test_support::container_exists;
use uuid::Uuid;

struct Fixture {
    _home: tempfile::TempDir,
    host: Arc<Host>,
    slot: Slot,
    issuer: Arc<issuer::Provider>,
    listener: tokio::task::JoinHandle<()>,
    account: String,
}

pub(super) async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(super) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap()
}

/// Follows a started sign-in through the local issuer, back to the callback.
pub(super) async fn follow_grant(http: &reqwest::Client, started: &Response) -> Url {
    let mut url = Url::parse(started.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    for _ in 0..2 {
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let response = http
            .get(url)
            .send()
            .await
            .map_err(|_| ())
            .expect("loopback grant failed");
        assert_eq!(response.status(), Code::SEE_OTHER);
        url = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    }
    url
}

impl Fixture {
    async fn start() -> Self {
        let mut fixture = Box::pin(Self::enroll()).await;
        assert_eq!(fixture.models().await.status(), Code::OK);
        fixture.issuer.check(1, 1);
        fixture
    }

    async fn enroll() -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let home = tempfile::Builder::new().prefix("recovery").tempdir_in("/tmp").unwrap();
        let (issuer, provider, listener) = issuer::Provider::start().await;
        let host = isolated_host(&home, provider).await;
        let mut session = Session {
            expires: Instant::now() + Duration::from_secs(3600),
            pending: None,
            slots: Default::default(),
        };
        let binding = [0; 32];
        let connect = Form::parse(b"slot=personal&intent=register&deployment=trogonai.local").unwrap();
        let start = auth::begin(&host, &mut session, binding, &connect, 0, true)
            .await
            .unwrap();
        assert_eq!(start.status(), Code::SEE_OTHER);
        let url = follow_grant(&http_client(), &start).await;
        assert_eq!(url.origin().ascii_serialization(), host.origin);
        assert_eq!(url.path(), "/auth/provider/callback");
        let receipt = Form::parse(url.query().unwrap().as_bytes()).unwrap();
        let response = Box::pin(auth::finish(&host, &mut session, binding, &receipt, false))
            .await
            .unwrap();
        assert_eq!(response.status(), Code::SEE_OTHER);
        let [mut slot, _] = session.slots;
        let account = format!("slot=personal&connectionId={}", slot.active.as_ref().unwrap().id);
        // The initial access token lasts just 20 seconds. Reading status must
        // leave it alone even when it is already inside the refresh window.
        for _ in 0..2 {
            let status = slot.status(&host, 0, true, false).await.unwrap();
            assert_eq!(body(status).await["state"], "active");
        }
        issuer.check(1, 0);
        Self {
            _home: home,
            host,
            slot,
            issuer,
            listener,
            account,
        }
    }

    fn connection(&self) -> &Connection {
        self.slot.active.as_deref().expect("connection remains active")
    }

    fn queue(&self, status: Code) {
        self.connection().service.queue_model_status(status.as_u16());
    }

    async fn models(&mut self) -> Response {
        let form = Form::parse(self.account.as_bytes()).unwrap();
        Box::pin(self.slot.operate("models", &form, true)).await.unwrap()
    }

    async fn prompt(&mut self, prompt: &str) -> Response {
        let form = Form::parse(format!("{}&model=gpt-6&prompt={prompt}", self.account).as_bytes()).unwrap();
        Box::pin(self.slot.operate("test", &form, true)).await.unwrap()
    }

    async fn history(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        let mut query = self.account.clone();
        loop {
            let form = Form::parse(query.as_bytes()).unwrap();
            let reply = Box::pin(self.slot.operate("ledger", &form, true)).await.unwrap();
            assert_eq!(reply.status(), Code::OK);
            let page = body(reply).await;
            events.extend_from_slice(page["events"].as_array().unwrap());
            let total = page["total"].as_u64().unwrap() as usize;
            let Some(cursor) = page["next"].as_str() else {
                assert_eq!(events.len(), total);
                events.reverse();
                return events;
            };
            assert!(events.len() < total);
            query = format!("{}&cursor={cursor}", self.account);
        }
    }

    async fn stop(mut self) {
        if let Some(connection) = self.slot.active.take() {
            Box::pin(connection.stop()).await;
        }
        self.listener.abort();
        self.host.shutdown().await;
    }
}

fn recovery(reply: &Response, expected: &str) {
    assert_eq!(reply.status(), Code::UNAUTHORIZED);
    assert_eq!(reply.headers()["x-trogonai-recovery"], expected);
}

// Pair each invocation with its terminal HTTP result across page boundaries.
// A replayed prompt or a third GET must fail even if the visible result matches.
fn assert_calls(events: &[Value], expected: &[(&str, u16)], rotations: usize) {
    let mut calls = Vec::new();
    for claim in events.iter().filter(|e| e["event"] == "InvocationClaimed") {
        let terminal = events
            .iter()
            .find(|e| e["event"] == "InvocationTerminal" && e["relay"] == claim["relay"])
            .unwrap();
        calls.push((
            claim["operation"].as_str().unwrap(),
            u16::try_from(terminal["httpStatus"].as_u64().unwrap()).unwrap(),
        ));
    }
    assert_eq!(calls, expected);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "CredentialRefreshCommitted")
            .count(),
        rotations
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn native_responses_checks_the_model_and_key_before_access_and_never_replays_a_rejected_post() {
    let mut f = Box::pin(Fixture::start()).await;
    let before = f.history().await;
    let key = Uuid::new_v4();
    let body = bytes::Bytes::from_static(
        br#"{
            "model":"gpt-6", "stream":true, "store":false,
            "input":[{"role":"user","content":[{"type":"input_text","text":"fixture-unauthorized"}]}],
            "tools":[], "future":1.00
        }"#,
    );
    for (model, invalid_key) in [("wrong-model", key), ("gpt-6", Uuid::nil())] {
        let request = f
            .connection()
            .service
            .native_responses(model, body.clone(), invalid_key);
        assert!(matches!(Box::pin(request).await, Err(RequestError::Unavailable)));
    }
    assert_eq!(f.history().await, before);
    f.issuer.check(1, 1);
    let request = f.connection().service.native_responses("gpt-6", body, key);
    assert!(matches!(
        Box::pin(request).await,
        Err(RequestError::UpstreamUnauthorized(Recovery::Recovered))
    ));
    f.issuer.check(1, 2);
    let events = f.history().await;
    assert_calls(&events, &[("models", 200), ("responses", 401), ("models", 200)], 2);
    let invocation = responses_invocation_id(key);
    let correlation = hex::encode(&Sha256::digest(invocation.to_string().as_bytes())[..8]);
    assert!(events.iter().any(|event| {
        event["operation"] == "responses"
            && event["event"] == "InvocationClaimed"
            && event["correlation"] == correlation
    }));
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_retries_signed_reads_once_without_replaying_prompts() {
    let mut f = Box::pin(Fixture::start()).await;
    let generation = f.connection().broker.generation().await;
    f.queue(Code::UNAUTHORIZED);
    let models = f.models().await;
    assert_eq!(models.status(), Code::OK);
    assert_eq!(body(models).await["data"][0]["id"], "gpt-6");
    f.issuer.check(1, 2);
    let prompt = f.prompt("fixture-unauthorized").await;
    recovery(&prompt, "recovered");
    assert_eq!(prompt.headers()["x-trogonai-upstream"], "1");
    f.issuer.check(1, 3);
    f.queue(Code::UNAUTHORIZED);
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "rejected");
    f.issuer.check(1, 4);
    assert!(f.connection().service.active().await.unwrap());
    assert_eq!(f.connection().broker.generation().await, generation + 3);
    let events = f.history().await;
    let replacements: Vec<_> = events
        .iter()
        .filter(|event| event["outcome"] == "replacement")
        .collect();
    assert_eq!(replacements.len(), 3);
    assert!(replacements.iter().all(|event| event["operation"] == "models"));
    assert_calls(
        &events,
        &[
            ("models", 200),
            ("models", 401),
            ("models", 200),
            ("responses", 401),
            ("models", 200),
            ("models", 401),
            ("models", 401),
        ],
        4,
    );
    f.issuer.check(1, 4);
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_preserves_access_for_provider_errors_and_refresh_throttling() {
    let mut f = Box::pin(Fixture::start()).await;
    let generation = f.connection().broker.generation().await;
    for status in [Code::FORBIDDEN, Code::TOO_MANY_REQUESTS, Code::SERVICE_UNAVAILABLE] {
        f.queue(status);
        let reply = f.models().await;
        assert_eq!(reply.status(), status);
        assert!(!reply.headers().contains_key("x-trogonai-recovery"));
    }
    assert_eq!(f.prompt("fixture-quota").await.status(), Code::TOO_MANY_REQUESTS);
    f.issuer.check(1, 1);
    f.issuer.fail_next_refresh(RefreshError::RateLimited);
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "unavailable");
    f.issuer.check(1, 2);
    assert!(f.connection().service.active().await.unwrap());
    assert_eq!(f.connection().broker.generation().await, generation);
    // Another user request inside Retry-After must not spend a second refresh.
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "unavailable");
    f.issuer.check(1, 2);
    assert_eq!(f.connection().broker.generation().await, generation);
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_requires_reconnect_on_explicit_invalid_grant() {
    let mut f = Box::pin(Fixture::start()).await;
    f.issuer.fail_next_refresh(RefreshError::InvalidGrant);
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "reconnect");
    assert!(f.slot.active.is_none());
    let status = f.slot.status(&f.host, 0, true, false).await.unwrap();
    assert_eq!(body(status).await["intent"], "reconnect");
    assert_eq!(f.models().await.status(), Code::CONFLICT);
    f.issuer.check(1, 2);
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_does_not_repeat_an_uncertain_refresh_or_destroy_the_connection() {
    let mut f = Box::pin(Fixture::start()).await;
    f.issuer.fail_next_refresh(RefreshError::Ambiguous);
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "unavailable");
    f.issuer.check(1, 2);
    let form = Form::parse(f.account.as_bytes()).unwrap();
    assert!(Box::pin(f.slot.operate("models", &form, true)).await.is_err());
    assert!(f.connection().service.active().await.unwrap());
    assert!(
        f.history()
            .await
            .iter()
            .any(|row| row["event"] == "CredentialRefreshOutcomeUnknown")
    );
    f.issuer.check(1, 2);
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_during_ordinary_expiry_does_not_claim_the_prompt_reached_the_provider() {
    let mut f = Box::pin(Fixture::enroll()).await;
    f.issuer.fail_next_refresh(RefreshError::InvalidGrant);
    let reply = f.prompt("not-sent").await;
    recovery(&reply, "reconnect");
    assert!(!reply.headers().contains_key("x-trogonai-upstream"));
    assert!(f.slot.active.is_none());
    f.issuer.check(1, 1);
    Box::pin(f.stop()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Docker, OpenBao and Node"]
async fn recovery_honors_the_issuers_earliest_refresh_even_after_a_confirmed_401() {
    let mut f = Box::pin(Fixture::enroll()).await;
    f.issuer.defer_next_rotation();
    assert_eq!(f.models().await.status(), Code::OK);
    f.issuer.check(1, 1);
    let generation = f.connection().broker.generation().await;
    f.queue(Code::UNAUTHORIZED);
    recovery(&f.models().await, "unavailable");
    assert!(f.connection().service.active().await.unwrap());
    assert_eq!(f.connection().broker.generation().await, generation);
    assert_eq!(
        f.history()
            .await
            .iter()
            .filter(|event| event["event"] == "CredentialRefreshDispatched")
            .count(),
        1
    );
    f.issuer.check(1, 1);
    Box::pin(f.stop()).await;
}

const BLOCKING_THREADS: usize = 4;

fn bounded_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(BLOCKING_THREADS)
        .enable_all()
        .build()
        .unwrap()
}

/// Takes every blocking thread, so no removal can run until the result is dropped.
fn hold_removals() -> Vec<std::sync::mpsc::Sender<()>> {
    let (hold, held): (Vec<_>, Vec<_>) = (0..BLOCKING_THREADS).map(|_| std::sync::mpsc::channel()).unzip();
    for held in held {
        tokio::task::spawn_blocking(move || held.recv());
    }
    hold
}

/// How many of the containers Docker still has.
async fn remaining(containers: &[String]) -> usize {
    let docker = docker_client_instance().await.unwrap();
    let mut remaining = 0;
    for id in containers {
        remaining += usize::from(container_exists(&docker, id).await.unwrap());
    }
    remaining
}

fn containers(servers: &Servers) -> Vec<String> {
    servers
        .running
        .iter()
        .map(|server| server.container_id().to_owned())
        .collect()
}

async fn isolated_host(home: &tempfile::TempDir, provider: ChatGpt) -> Arc<Host> {
    assert!(!compose(), "recovery tests require isolated storage");
    Host::start(home.path().to_owned(), 8443, provider, true).await.unwrap()
}

#[test]
#[ignore = "requires Docker, OpenBao and Node"]
fn a_disconnect_answers_before_its_containers_are_removed_and_shutdown_removes_them() {
    bounded_runtime().block_on(async {
        let mut f = Box::pin(Fixture::enroll()).await;
        let servers = containers(f.connection().servers.as_ref().unwrap());
        let hold = hold_removals();
        let form = Form::parse(f.account.as_bytes()).unwrap();
        let reply = tokio::time::timeout(
            Duration::from_secs(60),
            Box::pin(f.slot.operate("disconnect", &form, true)),
        )
        .await
        .expect("the disconnect waits for the removals")
        .unwrap();
        assert_eq!(reply.status(), Code::NO_CONTENT);
        assert_eq!(remaining(&servers).await, 4);
        drop(hold);
        Box::pin(f.stop()).await;
        assert_eq!(remaining(&servers).await, 0);
    });
}

#[test]
#[ignore = "requires Docker, OpenBao and Node"]
fn a_failed_enrollment_answers_before_its_containers_are_removed_and_shutdown_removes_them() {
    trogon_std::tls::install_default_crypto_provider();
    bounded_runtime().block_on(async {
        let home = tempfile::Builder::new().prefix("recovery").tempdir_in("/tmp").unwrap();
        let (_issuer, provider, listener) = issuer::Provider::start().await;
        let host = isolated_host(&home, provider.clone()).await;
        let mut servers = Servers::new(host.removals.clone());
        let key = SecretString::new(local_stack_tests::rotated_access()).unwrap();
        let enrollment = Box::pin(connection::Enrollment::start(
            &mut servers,
            &host.tenant,
            provider,
            Authorization::Router(key),
        ))
        .await;
        let started = containers(&servers);
        let hold = hold_removals();
        // Request live activation only after enrollment has allocated the containers.
        // The gateway must refuse it for the isolated identity.
        let result = tokio::time::timeout(
            Duration::from_secs(60),
            Box::pin(enrollment.activate(&host.tenant, host.person.clone(), false, servers)),
        )
        .await
        .expect("the failed enrollment waits for the removals");
        assert!(result.is_err());
        assert_eq!(remaining(&started).await, 4);
        drop(hold);
        host.shutdown().await;
        assert_eq!(remaining(&started).await, 0);
        listener.abort();
    });
}

#[test]
#[ignore = "requires Docker, OpenBao and Node"]
fn a_panic_while_the_broker_starts_leaves_its_containers_for_shutdown_to_remove() {
    trogon_std::tls::install_default_crypto_provider();
    bounded_runtime().block_on(async {
        let home = tempfile::Builder::new().prefix("recovery").tempdir_in("/tmp").unwrap();
        let (_issuer, provider, listener) = issuer::Provider::start().await;
        let host = isolated_host(&home, provider.clone()).await;
        let mut servers = Servers::new(host.removals.clone());
        // The last step of the broker's start panics on a subject it can't decode.
        let grant = Grant {
            registration: Registration {
                client_id: "registered".into(),
                subject_hash: String::new(),
            },
            access: SecretString::new(rotated_access()).unwrap(),
            refresh: SecretString::new(rotated_access()).unwrap(),
            expires_at: i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap() + 3600,
            earliest_refresh_at: None,
            scopes: vec!["openid".into()],
        };
        let start = connection::Enrollment::start(&mut servers, &host.tenant, provider, Authorization::Plan(grant));
        let started = std::panic::AssertUnwindSafe(Box::pin(start)).catch_unwind().await;
        assert!(started.is_err());
        let started = containers(&servers);
        assert_eq!(remaining(&started).await, 4);
        let hold = hold_removals();
        drop(servers);
        assert_eq!(remaining(&started).await, 4);
        drop(hold);
        host.shutdown().await;
        assert_eq!(remaining(&started).await, 0);
        listener.abort();
    });
}
