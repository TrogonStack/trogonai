//! Typed payload-limit behavior for NATS, Connect, local state, and workers.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::connect_network::{
    build_http_body_safe, ConnectNetwork, DEFAULT_CONNECT_BODY_LIMIT,
};
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::{ClientError, PayloadLimitKind, Result, PAYLOAD_TOO_LARGE_CODE};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{worker_subject, Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde_json::{json, Value as Json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

// ─── NATS stub ───────────────────────────────────────────────────────────────

struct NatsStub {
    url: String,
    ops: Arc<Mutex<Vec<String>>>,
    hpub_totals: Arc<Mutex<Vec<(usize, usize)>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for NatsStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_nats_stub(max_payload: usize) -> NatsStub {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let ops = Arc::new(Mutex::new(Vec::new()));
    let hpub_totals = Arc::new(Mutex::new(Vec::new()));
    let server_ops = ops.clone();
    let server_totals = hpub_totals.clone();
    let task = tokio::spawn(async move {
        let Ok((socket, _)) = listener.accept().await else {
            return;
        };
        let (read_half, mut write_half) = socket.into_split();
        let mut reader = BufReader::new(read_half);
        write_half
            .write_all(format!("INFO {{\"max_payload\":{max_payload}}}\r\n").as_bytes())
            .await
            .expect("write info");

        let mut subscription_id: Option<String> = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            let line = line.trim_end_matches("\r\n").to_owned();
            if line == "PING" {
                write_half.write_all(b"PONG\r\n").await.expect("pong");
            } else if line.starts_with("SUB ") {
                subscription_id = line.split_whitespace().last().map(str::to_owned);
                server_ops.lock().unwrap().push(line);
            } else if line.starts_with("HPUB ") {
                server_ops.lock().unwrap().push(line.clone());
                let parts: Vec<&str> = line.split_whitespace().collect();
                let headers_len: usize = parts[parts.len() - 2].parse().expect("headers len");
                let total_len: usize = parts[parts.len() - 1].parse().expect("total len");
                server_totals.lock().unwrap().push((headers_len, total_len));

                let mut body = vec![0u8; total_len + 2];
                reader.read_exact(&mut body).await.expect("hpub body");
                let headers = String::from_utf8_lossy(&body[..headers_len]);
                let reply_to = headers.lines().find_map(|header| {
                    header
                        .strip_prefix("Workflow-Reply-To: ")
                        .map(str::trim)
                        .map(str::to_owned)
                });
                if let (Some(reply_to), Some(sid)) = (reply_to, subscription_id.clone()) {
                    let message = format!("MSG {reply_to} {sid} 2\r\n{{}}\r\n");
                    write_half
                        .write_all(message.as_bytes())
                        .await
                        .expect("reply");
                }
            }
        }
    });
    NatsStub {
        url: format!("nats://{address}"),
        ops,
        hpub_totals,
        task,
    }
}

fn nats_request(kind: &str, data: Json) -> String {
    json!({
        "kind": kind,
        "head": {"corrId": "corr", "version": VERSION},
        "data": data,
    })
    .to_string()
}

async fn send_over_nats(url: &str, request: String) -> Result<String> {
    let network = durable_nats_sdk::network::NatsNetwork::connect(url, "origin").await?;
    network.send(request).await
}

// ─── HTTP stub ───────────────────────────────────────────────────────────────

struct HttpStub {
    url: String,
    requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for HttpStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn request_complete(buffer: &[u8]) -> bool {
    let Some(header_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let headers = String::from_utf8_lossy(&buffer[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    buffer.len() >= header_end + 4 + content_length
}

async fn start_http_stub(status: u16, body: String) -> HttpStub {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let requests = Arc::new(AtomicUsize::new(0));
    let server_requests = requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !request_complete(&request) {
                match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            server_requests.fetch_add(1, Ordering::SeqCst);
            let response = format!(
                "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    HttpStub {
        url: format!("http://{address}"),
        requests,
        task,
    }
}

fn connect_transport(url: String, body_limit: usize) -> Arc<Transport> {
    Arc::new(Transport::new(
        Arc::new(ConnectNetwork::with_timeout_and_body_limit(
            "nats://127.0.0.1:1",
            "origin",
            url,
            Duration::from_secs(5),
            body_limit,
        )),
        "origin",
    ))
}

#[tokio::test]
async fn client_config_http_body_limit_reaches_the_connect_transport() {
    let server = start_http_stub(200, "{}".to_owned()).await;
    let client = Client::connect(
        ClientConfig::new("nats://127.0.0.1:1", server.url.clone()).http_body_limit(16),
    )
    .await
    .expect("client");

    let error = client
        .promises()
        .get("p")
        .await
        .expect_err("a body over the configured limit is refused");
    assert!(
        matches!(
            error,
            ClientError::PayloadTooLarge {
                limit: 16,
                kind: PayloadLimitKind::Transport,
                ..
            }
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn client_config_rejects_a_zero_http_body_limit() {
    let result = Client::connect(
        ClientConfig::new("nats://127.0.0.1:1", "http://127.0.0.1:1").http_body_limit(0),
    )
    .await;
    match result {
        Err(ClientError::Terminal(reason)) => assert!(reason.contains("http_body_limit")),
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("a zero body limit was accepted"),
    }
}

// ─── Error shape ─────────────────────────────────────────────────────────────

#[test]
fn payload_too_large_error_is_public_and_not_retryable() {
    let error = ClientError::PayloadTooLarge {
        operation: "promise.create".to_owned(),
        observed: Some(11),
        limit: 10,
        kind: PayloadLimitKind::Transport,
        status: 400,
    };
    assert!(error.is_payload_too_large());
    assert_eq!(
        error.payload_limit_kind(),
        Some(PayloadLimitKind::Transport)
    );
    assert!(!error.is_infrastructure());
    assert!(!error.is_ambiguous_reply());
    assert_eq!(PAYLOAD_TOO_LARGE_CODE, "payload_too_large");
}

#[test]
fn payload_too_large_error_does_not_echo_the_payload() {
    let secret = "SECRET_PAYLOAD_VALUE_THAT_MUST_NOT_APPEAR";
    let error = ClientError::PayloadTooLarge {
        operation: "promise.create".to_owned(),
        observed: Some(40_000),
        limit: 32_512,
        kind: PayloadLimitKind::State,
        status: 400,
    };
    let rendered = error.to_string();
    assert!(!rendered.contains(secret), "{rendered}");
    let value = error.payload_too_large_failure_value().expect("value");
    let data = value.data.expect("data");
    assert!(!data.contains(secret), "{data}");
}

// ─── NATS transport ──────────────────────────────────────────────────────────

#[tokio::test]
async fn nats_request_size_matches_the_hpub_total_length() {
    let request = nats_request("promise.get", json!({"id": "p"}));
    let first = start_nats_stub(1_048_576).await;
    send_over_nats(&first.url, request.clone())
        .await
        .expect("sent");
    let (_, total) = first.hpub_totals.lock().unwrap()[0];

    let second = start_nats_stub(total).await;
    send_over_nats(&second.url, request.clone())
        .await
        .expect("a request exactly at max_payload is sent");
    assert!(second
        .ops
        .lock()
        .unwrap()
        .iter()
        .any(|op| op.starts_with("HPUB ")));

    let third = start_nats_stub(total - 1).await;
    let error = send_over_nats(&third.url, request)
        .await
        .expect_err("one byte over max_payload is refused");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            observed: Some(observed),
            limit,
            kind: PayloadLimitKind::Transport,
            status: 400,
            ..
        } if observed == total && limit == total - 1
    ));
}

#[tokio::test]
async fn nats_pre_send_refusal_does_not_subscribe_or_publish() {
    let request = nats_request("promise.get", json!({"id": "p"}));
    let first = start_nats_stub(1_048_576).await;
    send_over_nats(&first.url, request.clone())
        .await
        .expect("sent");
    let (_, total) = first.hpub_totals.lock().unwrap()[0];

    let stub = start_nats_stub(total - 1).await;
    let error = send_over_nats(&stub.url, request)
        .await
        .expect_err("oversized request is refused");
    assert!(matches!(error, ClientError::PayloadTooLarge { .. }));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ops = stub.ops.lock().unwrap();
    assert!(!ops.iter().any(|op| op.starts_with("SUB ")), "{ops:?}");
    assert!(!ops.iter().any(|op| op.starts_with("HPUB ")), "{ops:?}");
}

#[tokio::test]
async fn nats_pre_send_uses_the_connected_server_max_payload() {
    let request = nats_request("promise.create", json!({"id": "p"}));
    let stub = start_nats_stub(64).await;
    let error = send_over_nats(&stub.url, request)
        .await
        .expect_err("small advertised limit is used");
    match error {
        ClientError::PayloadTooLarge {
            operation,
            observed,
            limit,
            kind,
            ..
        } => {
            assert_eq!(operation, "promise.create");
            assert!(observed.is_some_and(|size| size > 64));
            assert_eq!(limit, 64);
            assert_eq!(kind, PayloadLimitKind::Transport);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

// ─── Connect transport ───────────────────────────────────────────────────────

#[test]
fn connect_body_limit_defaults_to_the_engine_limit() {
    let network = ConnectNetwork::new("nats://127.0.0.1:1", "origin", "http://127.0.0.1:1");
    assert_eq!(DEFAULT_CONNECT_BODY_LIMIT, 4_194_304);
    assert_eq!(network.body_limit(), DEFAULT_CONNECT_BODY_LIMIT);
}

#[test]
fn connect_body_limit_is_an_option() {
    let network = ConnectNetwork::new("nats://127.0.0.1:1", "origin", "http://127.0.0.1:1")
        .with_body_limit(1234);
    assert_eq!(network.body_limit(), 1234);
}

fn connect_body_len(kind: &str, data: Json) -> usize {
    build_http_body_safe(kind, "origin", data)
        .expect("body")
        .to_string()
        .len()
}

#[tokio::test]
async fn connect_pre_send_allows_a_body_exactly_at_the_limit() {
    let data = json!({"id": "p"});
    let limit = connect_body_len("promise.get", data.clone());
    let server = start_http_stub(200, "{}".to_owned()).await;
    let transport = connect_transport(server.url.clone(), limit);

    transport
        .send("promise.get", data)
        .await
        .expect("body exactly at the limit is sent");
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn connect_pre_send_refuses_one_byte_over_without_posting() {
    let data = json!({"id": "p"});
    let limit = connect_body_len("promise.get", data.clone());
    let server = start_http_stub(200, "{}".to_owned()).await;
    let transport = connect_transport(server.url.clone(), limit - 1);

    let error = transport
        .send("promise.get", data)
        .await
        .expect_err("oversized body is refused");
    match error {
        ClientError::PayloadTooLarge {
            operation,
            observed,
            limit: observed_limit,
            kind,
            status,
        } => {
            assert_eq!(operation, "promise.get");
            assert_eq!(observed, Some(limit));
            assert_eq!(observed_limit, limit - 1);
            assert_eq!(kind, PayloadLimitKind::Transport);
            assert_eq!(status, 429);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn connect_429_body_limit_maps_to_the_typed_error() {
    let server = start_http_stub(
        429,
        json!({
            "code": "resource_exhausted",
            "message": "request body size exceeds limit 4194304"
        })
        .to_string(),
    )
    .await;
    let transport = connect_transport(server.url.clone(), DEFAULT_CONNECT_BODY_LIMIT);

    let error = transport
        .send("promise.get", json!({"id": "p"}))
        .await
        .expect_err("body limit reply is typed");
    match error {
        ClientError::PayloadTooLarge {
            operation,
            observed,
            limit,
            kind,
            status,
        } => {
            assert_eq!(operation, "promise.get");
            assert_eq!(observed, None);
            assert_eq!(limit, 4_194_304);
            assert_eq!(kind, PayloadLimitKind::Transport);
            assert_eq!(status, 429);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn connect_other_resource_exhausted_keeps_its_existing_mapping() {
    let server = start_http_stub(
        429,
        json!({"code": "resource_exhausted", "message": "quota reached"}).to_string(),
    )
    .await;
    let transport = connect_transport(server.url.clone(), DEFAULT_CONNECT_BODY_LIMIT);

    let error = transport
        .send("promise.get", json!({"id": "p"}))
        .await
        .expect_err("other resource_exhausted keeps its mapping");
    assert!(matches!(error, ClientError::MalformedReply(_)), "{error:?}");
}

#[tokio::test]
async fn connect_state_refusal_maps_to_the_typed_error() {
    let server = start_http_stub(
        400,
        json!({
            "code": "invalid_argument",
            "message": "resulting state of 777 bytes exceeds the 512 byte payload limit"
        })
        .to_string(),
    )
    .await;
    let transport = connect_transport(server.url.clone(), DEFAULT_CONNECT_BODY_LIMIT);

    let error = transport
        .send("promise.create", json!({"id": "p", "timeoutAt": 1}))
        .await
        .expect_err("state refusal is typed");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            observed: Some(777),
            limit: 512,
            kind: PayloadLimitKind::State,
            status: 400,
            ..
        }
    ));
}

#[tokio::test]
async fn connect_other_invalid_argument_keeps_server_error() {
    let server = start_http_stub(
        400,
        json!({"code": "invalid_argument", "message": "bad request"}).to_string(),
    )
    .await;
    let transport = connect_transport(server.url.clone(), DEFAULT_CONNECT_BODY_LIMIT);

    let error = transport
        .send("promise.get", json!({"id": "p"}))
        .await
        .expect_err("ordinary invalid argument stays a server error");
    assert!(matches!(error, ClientError::ServerError { code: 400, .. }));
}

// ─── Engine state refusal over NATS and local ────────────────────────────────

struct StaticNetwork {
    status: i32,
    data: Json,
}

#[async_trait]
impl Network for StaticNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        Ok(json!({
            "kind": request["kind"],
            "head": {
                "corrId": request["head"]["corrId"],
                "status": self.status,
                "version": VERSION,
            },
            "data": self.data,
        })
        .to_string())
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        unreachable!("state mapping test does not subscribe")
    }

    fn new_inbox(&self) -> String {
        "_INBOX.test".to_owned()
    }
}

#[tokio::test]
async fn nats_state_refusal_maps_to_the_typed_error() {
    let network = Arc::new(StaticNetwork {
        status: 400,
        data: json!("resulting state of 999 bytes exceeds the 512 byte payload limit"),
    });
    let transport = Transport::new(network, "origin");
    let error = transport
        .send("promise.create", json!({"id": "p", "timeoutAt": 1}))
        .await
        .expect_err("state refusal is typed");
    match error {
        ClientError::PayloadTooLarge {
            operation,
            observed,
            limit,
            kind,
            status,
        } => {
            assert_eq!(operation, "promise.create");
            assert_eq!(observed, Some(999));
            assert_eq!(limit, 512);
            assert_eq!(kind, PayloadLimitKind::State);
            assert_eq!(status, 400);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn nats_other_400_keeps_server_error() {
    let network = Arc::new(StaticNetwork {
        status: 400,
        data: json!("bad request"),
    });
    let transport = Transport::new(network, "origin");
    let error = transport
        .send("promise.create", json!({"id": "p", "timeoutAt": 1}))
        .await
        .expect_err("ordinary 400 stays a server error");
    assert!(matches!(error, ClientError::ServerError { code: 400, .. }));
}

#[tokio::test]
async fn local_state_limit_returns_the_typed_error_and_leaves_no_state() {
    let network = LocalNetwork::new().with_payload_limit(Some(512));
    let request = nats_request(
        "promise.create",
        json!({
            "id": "too-big",
            "timeoutAt": 1,
            "param": {"data": "x".repeat(2_000)},
            "tags": {},
        }),
    );

    let error = network
        .send(request)
        .await
        .expect_err("local state refusal is typed");
    match error {
        ClientError::PayloadTooLarge {
            observed,
            limit,
            kind,
            ..
        } => {
            assert!(observed.is_some_and(|size| size > 512));
            assert_eq!(limit, 512);
            assert_eq!(kind, PayloadLimitKind::State);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(network.__promise_for_test("too-big").await.is_none());
}

#[tokio::test]
async fn local_other_400_keeps_server_error() {
    let network = LocalNetwork::new();
    let transport = Arc::new(Transport::new(Arc::new(network), "origin"));
    let error = transport
        .send("promise.create", json!({"id": ""}))
        .await
        .expect_err("ordinary local 400 stays a server error");
    assert!(matches!(error, ClientError::ServerError { code: 400, .. }));
}

// ─── Worker settlement ───────────────────────────────────────────────────────

async fn create_task(transport: &Arc<Transport>, id: &str, function: &str) {
    PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new(id, i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject("group")),
                )
                .tag("workflow:fn", function),
        )
        .await
        .expect("create task");
}

async fn run_task(registry: Arc<Registry>, transport: Arc<Transport>, id: &str) {
    let response = transport
        .send("task.get", json!({"id": id}))
        .await
        .expect("task.get");
    let version = response.data["task"]["version"].as_i64().expect("version") as i32;
    process_task(
        registry,
        transport,
        id,
        version,
        "pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await
    .expect("process_task");
}

fn oversized_value(byte: char, len: usize) -> Value {
    Value {
        headers: None,
        data: Some(byte.to_string().repeat(len)),
    }
}

#[tokio::test]
async fn worker_result_over_the_state_limit_settles_a_small_rejection() {
    let network = Arc::new(LocalNetwork::new().with_payload_limit(Some(2_048)));
    let transport = Arc::new(Transport::new(network, "origin"));
    create_task(&transport, "task", "big").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("big", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(oversized_value('x', 5_000))
        }
    });

    run_task(Arc::new(registry), transport.clone(), "task").await;

    let promise = PromiseClient::new(transport.clone())
        .get("task")
        .await
        .expect("promise");
    assert_eq!(promise.state, "rejected");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let data = promise.value.data.as_deref().expect("data");
    let decoded: Json = serde_json::from_str(data).expect("json");
    assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
    assert_eq!(decoded["operation"], "task.fulfill");
    assert_eq!(decoded["limit"], 2_048);
    assert_eq!(decoded["limitKind"], "state");
    assert!(decoded["size"].as_u64().is_some_and(|size| size > 2_048));
    assert!(!data.contains(&"x".repeat(5_000)));
}

struct FailingFulfillNetwork {
    inner: Arc<LocalNetwork>,
    always: bool,
    failed: AtomicBool,
    attempts: AtomicUsize,
}

impl FailingFulfillNetwork {
    fn new(inner: Arc<LocalNetwork>, always: bool) -> Self {
        Self {
            inner,
            always,
            failed: AtomicBool::new(false),
            attempts: AtomicUsize::new(0),
        }
    }

    fn error() -> ClientError {
        ClientError::PayloadTooLarge {
            operation: "task.fulfill".to_owned(),
            observed: Some(99_999),
            limit: 32_768,
            kind: PayloadLimitKind::Transport,
            status: 400,
        }
    }
}

#[async_trait]
impl Network for FailingFulfillNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        if request["kind"] == "task.fulfill" {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            let first = !self.failed.swap(true, Ordering::SeqCst);
            if self.always || first {
                return Err(Self::error());
            }
        }
        self.inner.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.inner.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.inner.new_inbox()
    }
}

#[tokio::test]
async fn worker_result_over_the_transport_limit_settles_a_small_rejection() {
    let inner = Arc::new(LocalNetwork::new());
    let network = Arc::new(FailingFulfillNetwork::new(inner, false));
    let transport = Arc::new(Transport::new(network.clone(), "origin"));
    create_task(&transport, "task", "big").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("big", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(oversized_value('y', 40_000))
        }
    });

    run_task(Arc::new(registry), transport.clone(), "task").await;

    let promise = PromiseClient::new(transport.clone())
        .get("task")
        .await
        .expect("promise");
    assert_eq!(promise.state, "rejected");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.attempts.load(Ordering::SeqCst), 2);
    let data = promise.value.data.as_deref().expect("data");
    let decoded: Json = serde_json::from_str(data).expect("json");
    assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
    assert_eq!(decoded["operation"], "task.fulfill");
    assert_eq!(decoded["size"], 99_999);
    assert_eq!(decoded["limit"], 32_768);
    assert_eq!(decoded["limitKind"], "transport");
    assert!(!data.contains(&"y".repeat(40_000)));
}

#[tokio::test]
async fn worker_function_payload_error_is_not_retried() {
    let network = Arc::new(LocalNetwork::new());
    let transport = Arc::new(Transport::new(network, "origin"));
    create_task(&transport, "task", "limited").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("limited", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(ClientError::PayloadTooLarge {
                operation: "promise.create".to_owned(),
                observed: Some(99_999),
                limit: 32_768,
                kind: PayloadLimitKind::Transport,
                status: 400,
            })
        }
    });

    run_task(Arc::new(registry), transport.clone(), "task").await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let promise = PromiseClient::new(transport.clone())
        .get("task")
        .await
        .expect("promise");
    assert_eq!(promise.state, "rejected");
    let data = promise.value.data.as_deref().expect("data");
    let decoded: Json = serde_json::from_str(data).expect("json");
    assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
    assert_eq!(decoded["operation"], "promise.create");
    assert_eq!(decoded["limitKind"], "transport");
}

#[tokio::test]
async fn worker_minimal_rejection_failure_stops_without_retry() {
    let inner = Arc::new(LocalNetwork::new());
    let network = Arc::new(FailingFulfillNetwork::new(inner, true));
    let transport = Arc::new(Transport::new(network.clone(), "origin"));
    create_task(&transport, "task", "big").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("big", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(oversized_value('x', 40_000))
        }
    });

    run_task(Arc::new(registry), transport.clone(), "task").await;

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(network.attempts.load(Ordering::SeqCst), 2);
    let promise = PromiseClient::new(transport.clone())
        .get("task")
        .await
        .expect("promise");
    assert_eq!(promise.state, "pending");
}

#[tokio::test]
async fn worker_failure_over_the_state_limit_settles_a_small_rejection() {
    let network = Arc::new(LocalNetwork::new().with_payload_limit(Some(2_048)));
    let transport = Arc::new(Transport::new(network, "origin"));
    create_task(&transport, "task", "fail").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("fail", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Err(ClientError::Terminal("z".repeat(5_000)))
        }
    });

    run_task(Arc::new(registry), transport.clone(), "task").await;

    let promise = PromiseClient::new(transport.clone())
        .get("task")
        .await
        .expect("promise");
    assert_eq!(promise.state, "rejected");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let data = promise.value.data.as_deref().expect("data");
    let decoded: Json = serde_json::from_str(data).expect("json");
    assert_eq!(decoded["code"], PAYLOAD_TOO_LARGE_CODE);
    assert_eq!(decoded["operation"], "task.fulfill");
    assert_eq!(decoded["limitKind"], "state");
    assert!(!data.contains(&"z".repeat(5_000)));
}

#[tokio::test]
async fn caller_observes_the_typed_error_from_a_worker_rejection() {
    let network = Arc::new(LocalNetwork::new().with_payload_limit(Some(2_048)));
    let transport = Arc::new(Transport::new(network, "origin"));
    let (_, handle) = PromiseClient::new(transport.clone())
        .create(
            CreateOptions::new("task", i64::MAX)
                .tag(
                    "workflow:target",
                    format!("nats://{}", worker_subject("group")),
                )
                .tag("workflow:fn", "big"),
        )
        .await
        .expect("create task");
    let mut registry = Registry::new();
    registry.register("big", |_ctx, _args| async move {
        Ok(oversized_value('q', 5_000))
    });

    run_task(Arc::new(registry), transport, "task").await;

    let error = handle.await_result().await.expect_err("typed rejection");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            kind: PayloadLimitKind::State,
            limit: 2_048,
            ..
        }
    ));
}
