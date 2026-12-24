//! Replay the language-neutral error decision fixture through the Rust SDK.
//!
//! The fixture lives at `conformance/errors/decisions.json`. Every entry is
//! exercised through the real transport, worker, context, promise, and codec
//! paths. An unrecognized reply must never authorize another irreversible
//! effect.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use durable_nats_sdk::codec;
use durable_nats_sdk::connect_network::ConnectNetwork;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::durable::{
    ensure_journal_consumed, ChildIdSequencer, DurableEngine, EffectsCache,
};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{decode_nats_message, LocalNetwork, Network, Transport};
use durable_nats_sdk::promises::{
    task_acquire, task_fulfill, task_heartbeat, CreateOptions, PromiseClient,
};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::signals::{SignalBindOptions, SignalClient, SignalSendOptions};
use durable_nats_sdk::wire::{HeartbeatItem, Value, VERSION};
use durable_nats_sdk::worker::{process_task, RegistrationOptions, Registry};
use futures::Stream;
use serde::Deserialize;
use serde_json::{json, Value as Json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const FIXTURE_ENV: &str = "DURABLE_ERROR_DECISIONS_FIXTURE";

#[derive(Debug, Deserialize)]
struct Fixture {
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, Deserialize)]
struct Entry {
    id: String,
    #[allow(dead_code)]
    operation: String,
    nats: Option<Json>,
    http: Option<Json>,
    #[allow(dead_code)]
    mutation_may_have_applied: bool,
    safe_action: String,
    irreversible_effect_authorized: bool,
    sdk_errors: BTreeMap<String, String>,
}

fn fixture_path() -> PathBuf {
    if let Some(path) = std::env::var_os(FIXTURE_ENV) {
        return PathBuf::from(path);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../conformance/errors/decisions.json")
}

fn fixture_entry(id: &str) -> &'static Entry {
    fixture()
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("fixture entry {id} is missing"))
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let path = fixture_path();
        let body = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "error decision fixture is missing or unreadable at {}: {error}",
                path.display()
            )
        });
        let fixture: Fixture = serde_json::from_str(&body).unwrap_or_else(|error| {
            panic!(
                "error decision fixture is invalid JSON at {}: {error}",
                path.display()
            )
        });
        assert!(
            !fixture.entries.is_empty(),
            "error decision fixture has no entries"
        );
        fixture
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Observed {
    ServerError {
        code: i32,
    },
    ServerReply {
        code: i32,
        data_code: Option<String>,
        data_reason: Option<String>,
    },
    CancelRefusal {
        status: i32,
        code: &'static str,
    },
    MalformedReply,
    NetworkError,
    AwaitTimeout,
    RequestTimeout {
        millis: u64,
    },
    LeaseLost {
        task_id: String,
        version: i32,
    },
    SuspendRefused {
        status: i32,
    },
    CodecError,
    Base64Error,
    Ok {
        reconciles: bool,
    },
}

fn observe(error: &ClientError) -> Observed {
    match error {
        ClientError::ServerError { code, .. } => Observed::ServerError { code: *code },
        ClientError::MalformedReply(_) => Observed::MalformedReply,
        ClientError::NetworkError(_) => Observed::NetworkError,
        ClientError::AwaitTimeout => Observed::AwaitTimeout,
        ClientError::RequestTimeout { millis } => Observed::RequestTimeout { millis: *millis },
        ClientError::LeaseLost(lease) => Observed::LeaseLost {
            task_id: lease.task_id.clone(),
            version: lease.version,
        },
        ClientError::SuspendRefused { status, .. } => Observed::SuspendRefused { status: *status },
        ClientError::CodecError(_) => Observed::CodecError,
        ClientError::Base64Error(_) => Observed::Base64Error,
        ClientError::ServerReply { code, data, .. } => Observed::ServerReply {
            code: *code,
            data_code: data
                .get("code")
                .and_then(|code| code.as_str())
                .map(str::to_owned),
            data_reason: data
                .get("reason")
                .and_then(|reason| reason.as_str())
                .map(str::to_owned),
        },
        ClientError::CancelNotFound { .. } => Observed::CancelRefusal {
            status: 404,
            code: "not_found",
        },
        ClientError::UnsupportedReasonVersion { .. } => Observed::CancelRefusal {
            status: 400,
            code: "unsupported_reason_version",
        },
        ClientError::CancelIdConflict { .. } => Observed::CancelRefusal {
            status: 409,
            code: "cancel_id_conflict",
        },
        ClientError::NotAcquired { .. } => Observed::CancelRefusal {
            status: 409,
            code: "not_acquired",
        },
        ClientError::LeaseHolderMismatch { .. } => Observed::CancelRefusal {
            status: 409,
            code: "lease_holder_mismatch",
        },
        ClientError::AckConflict { .. } => Observed::CancelRefusal {
            status: 409,
            code: "ack_conflict",
        },
        ClientError::ReconcileConflict { .. } => Observed::CancelRefusal {
            status: 409,
            code: "reconcile_conflict",
        },
        ClientError::ParentCanceled { .. } => Observed::CancelRefusal {
            status: 409,
            code: "parent_canceled",
        },
        other => panic!("unexpected error variant: {other:?}"),
    }
}

fn status_decision(code: i32) -> &'static str {
    match code {
        400 | 401 | 403 | 422 | 501 => "correct_request",
        404 | 409 => "reconcile",
        0 | 408 | 429 | 500 | 503 => "retry_same_identity",
        _ => "reconcile",
    }
}

fn decision_for(observed: &Observed) -> &'static str {
    match observed {
        Observed::ServerError { code } => status_decision(*code),
        Observed::ServerReply {
            code,
            data_code,
            data_reason,
        } => {
            if *code == 409 && data_reason.as_deref() == Some("version_mismatch") {
                return "correct_request";
            }
            match data_code.as_deref() {
                // The engine distinguishes these refusals from a generic
                // conflict only through `data.code`.
                Some("expired") | Some("generation_closed") => "correct_request",
                _ => status_decision(*code),
            }
        }
        Observed::CancelRefusal { status, .. } => status_decision(*status),
        Observed::MalformedReply => "reconcile",
        Observed::NetworkError => "retry_same_identity",
        Observed::AwaitTimeout | Observed::RequestTimeout { .. } => "reconcile",
        Observed::LeaseLost { .. } | Observed::SuspendRefused { .. } => "reconcile",
        Observed::CodecError | Observed::Base64Error => "park",
        Observed::Ok { reconciles: true } => "reconcile",
        Observed::Ok { reconciles: false } => "stop",
    }
}

fn expected_safe_action(entry: &Entry) -> &str {
    &entry.safe_action
}

fn signal_data_code(entry: &Entry) -> Option<String> {
    let described = entry.sdk_errors.get("rust")?;
    let (_, rest) = described.split_once("data.code ")?;
    let code: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!code.is_empty()).then_some(code)
}

fn signal_request(entry: &Entry) -> (&'static str, Json) {
    match entry.id.as_str() {
        "signal_send_conflict"
        | "signal_send_expired"
        | "signal_send_workflow_finished"
        | "signal_send_generation_closed"
        | "signal_inbox_full" => (
            "signal.send",
            json!({
                "inbox": "inbox",
                "signal": "signal",
                "messageId": "message",
                "payload": {},
            }),
        ),
        "signal_receipt_missing" => (
            "signal.receipt",
            json!({"inbox": "inbox", "signal": "signal", "messageId": "message"}),
        ),
        "signal_bind_conflict"
        | "signal_bind_generation_closed"
        | "signal_bind_workflow_finished" => (
            "signal.bind",
            json!({"inbox": "inbox", "generation": 1, "taskId": "task"}),
        ),
        other => panic!("not a signal entry: {other}"),
    }
}

fn cancel_request(entry: &Entry) -> (&'static str, Json) {
    match entry.operation.as_str() {
        "cancel.request" => (
            "cancel.request",
            json!({
                "id": "run",
                "cancelId": "cancel",
                "reason": {"version": 1, "code": "stop", "detail": ""},
            }),
        ),
        "cancel.get" => ("cancel.get", json!({"id": "run"})),
        "cancel.ack" => (
            "cancel.ack",
            json!({
                "id": "run",
                "pid": "pid",
                "version": 1,
                "effect": {"certainty": "none"},
                "cleanup": {"outcome": "completed"},
            }),
        ),
        "cancel.reconcile" => (
            "cancel.reconcile",
            json!({"id": "run", "outcome": "no_effect", "evidence": ""}),
        ),
        "promise.create" => (
            "promise.create",
            json!({
                "id": "run.0",
                "timeoutAt": 1,
                "param": {},
                "tags": {"workflow:parent": "run"},
            }),
        ),
        "task.create" => (
            "task.create",
            json!({
                "pid": "pid",
                "ttl": 1000,
                "action": {
                    "kind": "promise.create",
                    "head": {"corrId": "", "version": VERSION},
                    "data": {
                        "id": "run.0",
                        "timeoutAt": 1,
                        "param": {},
                        "tags": {"workflow:parent": "run"},
                    },
                },
            }),
        ),
        other => panic!("not a cancel operation: {other}"),
    }
}

fn expectations() -> BTreeMap<&'static str, (Option<Observed>, Option<Observed>)> {
    let server = |code| Some(Observed::ServerError { code });
    let server_reply = |code, data_code: &str| {
        Some(Observed::ServerReply {
            code,
            data_code: Some(data_code.to_owned()),
            data_reason: None,
        })
    };
    let task_version_mismatch = || {
        Some(Observed::ServerReply {
            code: 409,
            data_code: Some("version_mismatch".to_owned()),
            data_reason: Some("version_mismatch".to_owned()),
        })
    };
    let cancel_refusal = |status, code| Some(Observed::CancelRefusal { status, code });
    let lease = |task_id: &str, version| {
        Some(Observed::LeaseLost {
            task_id: task_id.to_owned(),
            version,
        })
    };
    BTreeMap::from([
        ("malformed_input_request", (server(400), server(400))),
        ("malformed_input_envelope", (server(400), server(400))),
        ("quota_state_payload_limit", (server(400), server(400))),
        ("unavailable_engine_nats_no_responder", (server(503), None)),
        (
            "unavailable_engine_http_connect",
            (None, Some(Observed::NetworkError)),
        ),
        ("unavailable_engine_http_503", (None, server(503))),
        ("missing_evidence_promise_get", (server(404), server(404))),
        ("missing_evidence_task_acquire", (server(404), server(404))),
        (
            "lease_conflict_task_acquire_version_mismatch",
            (task_version_mismatch(), task_version_mismatch()),
        ),
        (
            "malformed_input_function_version",
            (server(400), server(400)),
        ),
        ("lease_conflict_fulfill", (lease("t", 1), lease("t", 1))),
        ("lease_conflict_suspend", (lease("t", 1), lease("t", 1))),
        (
            "lease_conflict_heartbeat",
            (
                Some(Observed::Ok { reconciles: true }),
                Some(Observed::Ok { reconciles: true }),
            ),
        ),
        (
            "corrupt_payload_value_decode",
            (Some(Observed::Base64Error), Some(Observed::Base64Error)),
        ),
        (
            "unknown_future_error",
            (server(418), Some(Observed::MalformedReply)),
        ),
        (
            "local_wait_timeout",
            (
                Some(Observed::AwaitTimeout),
                Some(Observed::RequestTimeout { millis: 50 }),
            ),
        ),
        // Signal kinds are exercised through SignalClient. Both transports
        // report the engine status and preserve the engine's data.code.
        (
            "signal_inbox_full",
            (
                server_reply(429, "inbox_full"),
                server_reply(429, "inbox_full"),
            ),
        ),
        (
            "signal_send_conflict",
            (server_reply(409, "conflict"), server_reply(409, "conflict")),
        ),
        (
            "signal_send_expired",
            (server_reply(410, "expired"), server_reply(410, "expired")),
        ),
        (
            "signal_send_workflow_finished",
            (
                server_reply(409, "workflow_finished"),
                server_reply(409, "workflow_finished"),
            ),
        ),
        (
            "signal_send_generation_closed",
            (
                server_reply(409, "generation_closed"),
                server_reply(409, "generation_closed"),
            ),
        ),
        ("signal_receipt_missing", (server(404), server(404))),
        (
            "signal_bind_conflict",
            (server_reply(409, "conflict"), server_reply(409, "conflict")),
        ),
        (
            "signal_bind_generation_closed",
            (
                server_reply(409, "generation_closed"),
                server_reply(409, "generation_closed"),
            ),
        ),
        (
            "signal_bind_workflow_finished",
            (
                server_reply(409, "workflow_finished"),
                server_reply(409, "workflow_finished"),
            ),
        ),
        (
            "cancel_request_not_found",
            (
                cancel_refusal(404, "not_found"),
                cancel_refusal(404, "not_found"),
            ),
        ),
        (
            "cancel_get_not_found",
            (
                cancel_refusal(404, "not_found"),
                cancel_refusal(404, "not_found"),
            ),
        ),
        (
            "cancel_ack_not_found",
            (
                cancel_refusal(404, "not_found"),
                cancel_refusal(404, "not_found"),
            ),
        ),
        (
            "cancel_reconcile_not_found",
            (
                cancel_refusal(404, "not_found"),
                cancel_refusal(404, "not_found"),
            ),
        ),
        (
            "cancel_request_intent_conflict",
            (
                cancel_refusal(409, "cancel_id_conflict"),
                cancel_refusal(409, "cancel_id_conflict"),
            ),
        ),
        (
            "cancel_request_unsupported_reason_version",
            (
                cancel_refusal(400, "unsupported_reason_version"),
                cancel_refusal(400, "unsupported_reason_version"),
            ),
        ),
        (
            "cancel_ack_not_acquired",
            (
                cancel_refusal(409, "not_acquired"),
                cancel_refusal(409, "not_acquired"),
            ),
        ),
        (
            "cancel_ack_lease_holder_mismatch",
            (
                cancel_refusal(409, "lease_holder_mismatch"),
                cancel_refusal(409, "lease_holder_mismatch"),
            ),
        ),
        (
            "cancel_ack_conflict",
            (
                cancel_refusal(409, "ack_conflict"),
                cancel_refusal(409, "ack_conflict"),
            ),
        ),
        (
            "cancel_reconcile_conflict",
            (
                cancel_refusal(409, "reconcile_conflict"),
                cancel_refusal(409, "reconcile_conflict"),
            ),
        ),
        (
            "cancel_parent_canceled_promise_create",
            (
                cancel_refusal(409, "parent_canceled"),
                cancel_refusal(409, "parent_canceled"),
            ),
        ),
        (
            "cancel_parent_canceled_task_create",
            (
                cancel_refusal(409, "parent_canceled"),
                cancel_refusal(409, "parent_canceled"),
            ),
        ),
    ])
}

#[test]
fn fixture_entries_and_rust_expectations_match_exactly() {
    let fixture = fixture();
    let expectations = expectations();
    let ids: BTreeSet<&str> = fixture
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    let expected_ids: BTreeSet<&str> = expectations.keys().copied().collect();
    assert_eq!(ids, expected_ids, "fixture entries and expectations differ");
    assert_eq!(
        fixture.entries.len(),
        ids.len(),
        "fixture entry ids are not unique"
    );

    for entry in &fixture.entries {
        let (nats, http) = &expectations[entry.id.as_str()];
        assert_eq!(
            nats.is_some(),
            entry.nats.is_some(),
            "{}: NATS expectation does not match the fixture",
            entry.id
        );
        assert_eq!(
            http.is_some(),
            entry.http.is_some(),
            "{}: HTTP expectation does not match the fixture",
            entry.id
        );
        assert!(
            !entry.irreversible_effect_authorized,
            "{}: fixture must not authorize an irreversible effect",
            entry.id
        );
    }
}

#[derive(Clone)]
enum ReplySpec {
    Json(String),
    ServerError { code: i32, message: String },
    AwaitTimeout,
}

impl ReplySpec {
    fn result(&self) -> Result<String> {
        match self {
            ReplySpec::Json(body) => Ok(body.clone()),
            ReplySpec::ServerError { code, message } => Err(ClientError::ServerError {
                code: *code,
                message: message.clone(),
            }),
            ReplySpec::AwaitTimeout => Err(ClientError::AwaitTimeout),
        }
    }
}

struct StaticNetwork {
    reply: ReplySpec,
    hits: AtomicUsize,
}

impl StaticNetwork {
    fn new(reply: ReplySpec) -> Self {
        Self {
            reply,
            hits: AtomicUsize::new(0),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Network for StaticNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        self.hits.fetch_add(1, Ordering::SeqCst);
        let body = self.reply.result()?;
        {
            let mut value: Json = serde_json::from_str(&body)?;
            if value["head"]["corrId"] == json!("@echo") {
                value["head"]["corrId"] = request["head"]["corrId"].clone();
            }
            Ok(value.to_string())
        }
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        Ok(Box::pin(futures::stream::empty()))
    }

    fn new_inbox(&self) -> String {
        "_INBOX.static".to_owned()
    }
}

fn corrupt_promise_json(id: &str) -> Json {
    json!({
        "id": id,
        "state": "pending",
        "param": {"data": "bm90IGpzb24"},
        "value": {},
        "tags": {},
        "timeoutAt": 1,
        "createdAt": 1,
    })
}

fn promise_json(id: &str, state: &str) -> Json {
    json!({
        "id": id,
        "state": state,
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 1,
        "createdAt": 1,
    })
}

fn task_json(id: &str, version: i32) -> Json {
    json!({
        "id": id,
        "state": "acquired",
        "version": version,
        "resumes": [],
        "ttl": 1000,
        "pid": "pid",
    })
}

fn worker_promise_json(id: &str, fn_name: &str) -> Json {
    let mut promise = promise_json(id, "pending");
    promise["tags"] = json!({
        "workflow:fn": fn_name,
        "workflow:target": "nats://workers.test",
    });
    promise
}

fn nats_reply_template(entry: &Entry) -> String {
    let spec = entry.nats.as_ref().expect("NATS fixture entry");
    let data = match spec.get("data_shape").and_then(Json::as_str) {
        Some("string") => json!("bad request"),
        Some("object") if entry.id == "corrupt_payload_value_decode" => {
            json!({"promise": corrupt_promise_json("corrupt")})
        }
        Some("connect_error") => {
            let mut data = json!({"message": format!("fixture {}", entry.id)});
            if let Some(code) = signal_data_code(entry) {
                data["code"] = json!(code);
            }
            if let Some(reason) = spec["data_reason"].as_str() {
                data["reason"] = json!(reason);
                if data.get("code").is_none() {
                    data["code"] = json!(reason);
                }
            }
            data
        }
        Some("object") => {
            let mut data = json!({});
            if let Some(code) = signal_data_code(entry) {
                data["code"] = json!(code);
                data["message"] = json!(format!("fixture {}", entry.id));
            }
            data
        }
        _ => json!({}),
    };
    let corr_id = spec
        .get("corrId")
        .and_then(Json::as_str)
        .map(|value| json!(value))
        .unwrap_or_else(|| json!("@echo"));
    json!({
        "kind": spec.get("kind").and_then(Json::as_str).unwrap_or(""),
        "head": {
            "corrId": corr_id,
            "status": spec.get("status").and_then(Json::as_i64).unwrap_or(200),
            "version": VERSION,
        },
        "data": data,
    })
    .to_string()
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

struct TestServer {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve_repeating(status: u16, body: String) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP listener");
    let address = listener.local_addr().expect("HTTP listener address");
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
            let response = format!(
                "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    TestServer {
        url: format!("http://{address}"),
        task,
    }
}

async fn serve_stalled() -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled listener");
    let address = listener.local_addr().expect("stalled listener address");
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
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                .await;
        }
    });
    TestServer {
        url: format!("http://{address}"),
        task,
    }
}

fn closed_http_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind closed port");
    let address = listener.local_addr().expect("closed port address");
    drop(listener);
    format!("http://{address}")
}

fn connect_transport(url: String, timeout_ms: u64) -> Arc<Transport> {
    Arc::new(Transport::new(
        Arc::new(ConnectNetwork::with_timeout(
            "nats://127.0.0.1:1",
            "test",
            url,
            Duration::from_millis(timeout_ms),
        )),
        "test",
    ))
}

fn http_error_message(entry: &Entry) -> String {
    if let Some(prefix) = entry
        .http
        .as_ref()
        .and_then(|spec| spec["message_prefix"].as_str())
    {
        return format!("{prefix}fixture {}", entry.id);
    }
    if entry.id.starts_with("signal_") || entry.id.starts_with("cancel_") {
        if let Some(code) = signal_data_code(entry) {
            // Match the engine's Connect error message. The SDK recovers
            // data.code from this deterministic prefix.
            return format!("{} failed: {}: fixture {}", entry.operation, code, entry.id);
        }
    }
    "fixture error".to_owned()
}

fn http_reply(entry: &Entry) -> (u16, String) {
    let spec = entry.http.as_ref().expect("HTTP fixture entry");
    let status = spec["status"].as_u64().expect("HTTP status") as u16;
    let body = if status >= 400 {
        json!({
            "code": spec.get("code").and_then(Json::as_str).unwrap_or(""),
            "message": http_error_message(entry),
        })
    } else if entry.id == "corrupt_payload_value_decode" {
        json!({"promise": corrupt_promise_json("corrupt")})
    } else if entry.id == "lease_conflict_heartbeat" {
        json!({"status": 200})
    } else {
        json!({})
    };
    (status, body.to_string())
}

async fn probe_with_transport(entry: &Entry, transport: Arc<Transport>) -> Observed {
    let promises = PromiseClient::new(transport.clone());
    match entry.id.as_str() {
        "malformed_input_request" => match promises.resolve("p", Value::default()).await {
            Err(error) => observe(&error),
            Ok(_) => panic!("malformed_input_request unexpectedly succeeded"),
        },
        "malformed_input_envelope" => match transport.send("promise.get", json!({"id": "p"})).await
        {
            Err(error) => observe(&error),
            Ok(_) => panic!("malformed_input_envelope unexpectedly succeeded"),
        },
        "quota_state_payload_limit" => {
            match promises
                .create(CreateOptions::new("p", i64::MAX).param(Value::default()))
                .await
            {
                Err(error) => observe(&error),
                Ok(_) => panic!("quota_state_payload_limit unexpectedly succeeded"),
            }
        }
        "missing_evidence_promise_get" => match promises.get("p").await {
            Err(error) => observe(&error),
            Ok(_) => panic!("missing_evidence_promise_get unexpectedly succeeded"),
        },
        "missing_evidence_task_acquire" => {
            match task_acquire(&transport, "t", 1, "pid", 1000).await {
                Err(error) => observe(&error),
                Ok(_) => panic!("missing_evidence_task_acquire unexpectedly succeeded"),
            }
        }
        "lease_conflict_task_acquire_version_mismatch" => {
            match task_acquire(&transport, "t", 1, "pid", 1000).await {
                Err(error) => observe(&error),
                Ok(_) => {
                    panic!("lease_conflict_task_acquire_version_mismatch unexpectedly succeeded")
                }
            }
        }
        "malformed_input_function_version" => {
            match promises
                .create(CreateOptions::new("p", i64::MAX).param(Value::default()))
                .await
            {
                Err(error) => observe(&error),
                Ok(_) => panic!("malformed_input_function_version unexpectedly succeeded"),
            }
        }
        "lease_conflict_fulfill" => {
            match task_fulfill(&transport, "t", 1, "resolved", Value::default()).await {
                Err(error) => observe(&error),
                Ok(_) => panic!("lease_conflict_fulfill unexpectedly succeeded"),
            }
        }
        "lease_conflict_suspend" => {
            match DurableEngine::new(transport.clone())
                .suspend_task("t", 1, &["child".to_owned()])
                .await
            {
                Err(error) => observe(&error),
                Ok(_) => panic!("lease_conflict_suspend unexpectedly succeeded"),
            }
        }
        "lease_conflict_heartbeat" => {
            match task_heartbeat(
                &transport,
                "pid",
                vec![HeartbeatItem {
                    id: "t".to_owned(),
                    version: 1,
                }],
            )
            .await
            {
                Ok(()) => Observed::Ok { reconciles: true },
                Err(error) => observe(&error),
            }
        }
        "corrupt_payload_value_decode" => {
            let promise = promises
                .get("corrupt")
                .await
                .expect("corrupt promise reply should parse");
            match codec::decode::<Json>(&promise.param) {
                Err(error) => observe(&error),
                Ok(_) => panic!("corrupt payload unexpectedly decoded"),
            }
        }
        "unknown_future_error" => match promises.get("p").await {
            Err(error) => observe(&error),
            Ok(_) => panic!("unknown_future_error unexpectedly succeeded"),
        },
        "local_wait_timeout" => match transport.send("promise.get", json!({"id": "p"})).await {
            Err(error) => observe(&error),
            Ok(_) => panic!("local_wait_timeout unexpectedly succeeded"),
        },
        "unavailable_engine_http_503" => match promises.get("p").await {
            Err(error) => observe(&error),
            Ok(_) => panic!("unavailable_engine_http_503 unexpectedly succeeded"),
        },
        "signal_inbox_full"
        | "signal_send_conflict"
        | "signal_send_expired"
        | "signal_send_workflow_finished"
        | "signal_send_generation_closed"
        | "signal_receipt_missing"
        | "signal_bind_conflict"
        | "signal_bind_generation_closed"
        | "signal_bind_workflow_finished" => {
            let signals = SignalClient::new(transport.clone());
            let result = if entry.id == "signal_receipt_missing" {
                signals
                    .receipt("inbox", "signal", "message")
                    .await
                    .map(|_| ())
            } else if entry.id.starts_with("signal_bind_") {
                signals
                    .bind(SignalBindOptions::new("inbox", 1, "task"))
                    .await
                    .map(|_| ())
            } else {
                signals
                    .send(SignalSendOptions::new("inbox", "signal", "message"))
                    .await
                    .map(|_| ())
            };
            match result {
                Err(error) => observe(&error),
                Ok(_) => panic!("{} unexpectedly succeeded", entry.id),
            }
        }
        id if id.starts_with("cancel_") => {
            let (kind, data) = cancel_request(entry);
            match transport.send(kind, data).await {
                Err(error) => observe(&error),
                Ok(_) => panic!("{id} unexpectedly succeeded"),
            }
        }
        other => panic!("no transport probe for {other}"),
    }
}

async fn probe_nats(entry: &Entry) -> Observed {
    if entry.id == "unavailable_engine_nats_no_responder" {
        let message = async_nats::Message {
            subject: String::from("test").into(),
            reply: None,
            payload: Bytes::new(),
            headers: None,
            status: Some(async_nats::StatusCode::NO_RESPONDERS),
            description: Some("no responders".to_owned()),
            length: 0,
        };
        return match decode_nats_message(&message) {
            Err(error) => observe(&error),
            Ok(_) => panic!("no-responder reply unexpectedly produced a payload"),
        };
    }
    let reply = if entry.id == "local_wait_timeout" {
        ReplySpec::AwaitTimeout
    } else {
        ReplySpec::Json(nats_reply_template(entry))
    };
    let network = Arc::new(StaticNetwork::new(reply));
    if entry.id.starts_with("signal_") || entry.id.starts_with("cancel_") {
        let (kind, data) = if entry.id.starts_with("signal_") {
            signal_request(entry)
        } else {
            cancel_request(entry)
        };
        let request = json!({
            "kind": kind,
            "head": {"corrId": "raw", "version": VERSION},
            "data": data,
        });
        let raw = network
            .send(request.to_string())
            .await
            .expect("raw signal request");
        let raw: Json = serde_json::from_str(&raw).expect("raw signal reply JSON");
        assert_eq!(
            raw["head"]["status"],
            entry.nats.as_ref().unwrap()["status"],
            "{} raw request status",
            entry.id
        );
        if let Some(code) = signal_data_code(entry) {
            assert_eq!(
                raw["data"]["code"],
                json!(code),
                "{} raw data.code",
                entry.id
            );
        }
    }
    let transport = Arc::new(Transport::new(network, "test"));
    probe_with_transport(entry, transport).await
}

async fn probe_http(entry: &Entry) -> Observed {
    if entry.id == "unavailable_engine_http_connect" {
        let transport = connect_transport(closed_http_url(), 200);
        return match transport.send("promise.get", json!({"id": "p"})).await {
            Err(error) => observe(&error),
            Ok(_) => panic!("connection refusal unexpectedly succeeded"),
        };
    }
    if entry.id == "local_wait_timeout" {
        let server = serve_stalled().await;
        let transport = connect_transport(server.url.clone(), 50);
        let observed = match transport.send("promise.get", json!({"id": "p"})).await {
            Err(error) => observe(&error),
            Ok(_) => panic!("local timeout unexpectedly succeeded"),
        };
        drop(server);
        return observed;
    }

    let (status, body) = http_reply(entry);
    let server = serve_repeating(status, body).await;
    let transport = connect_transport(server.url.clone(), 5000);
    let observed = probe_with_transport(entry, transport).await;
    drop(server);
    observed
}

#[tokio::test]
async fn every_fixture_entry_matches_the_decision_table_on_nats() {
    for entry in &fixture().entries {
        let Some(expected) = &expectations()[entry.id.as_str()].0 else {
            continue;
        };
        let observed = probe_nats(entry).await;
        assert_eq!(&observed, expected, "{} NATS", entry.id);
        assert_eq!(
            decision_for(&observed),
            expected_safe_action(entry),
            "{} NATS decision",
            entry.id
        );
        assert!(!entry.irreversible_effect_authorized);
    }
}

#[tokio::test]
async fn every_fixture_entry_matches_the_decision_table_on_http() {
    for entry in &fixture().entries {
        let Some(expected) = &expectations()[entry.id.as_str()].1 else {
            continue;
        };
        let observed = probe_http(entry).await;
        assert_eq!(&observed, expected, "{} HTTP", entry.id);
        assert_eq!(
            decision_for(&observed),
            expected_safe_action(entry),
            "{} HTTP decision",
            entry.id
        );
        assert!(!entry.irreversible_effect_authorized);
    }
}

#[tokio::test]
async fn version_mismatch_reason_selects_correct_request_on_both_transports() {
    let entry = fixture_entry("lease_conflict_task_acquire_version_mismatch");
    assert_eq!(entry.safe_action, "correct_request");
    for observed in [probe_nats(entry).await, probe_http(entry).await] {
        assert!(
            matches!(
                &observed,
                Observed::ServerReply {
                    code: 409,
                    data_code,
                    data_reason,
                } if data_code.as_deref() == Some("version_mismatch")
                    && data_reason.as_deref() == Some("version_mismatch")
            ),
            "{observed:?}"
        );
        assert_eq!(decision_for(&observed), "correct_request");
    }
}

#[test]
fn version_mismatch_requires_a_task_refusal_not_a_mention() {
    for (kind, message) in [
        (
            "task.acquire",
            "ownership lost during version_mismatch check",
        ),
        (
            "task.acquire",
            "task.acquire failed: other: version_mismatch",
        ),
        (
            "task.fulfill",
            "task.acquire failed: version_mismatch: incompatible",
        ),
    ] {
        let reply = durable_nats_sdk::connect_network::reconstruct_response(
            kind,
            "corr",
            409,
            json!({"code": "already_exists", "message": message}),
        );
        assert_eq!(reply["data"], message);
    }
}

#[tokio::test]
async fn unknown_task_reason_keeps_reconcile_on_both_transports() {
    let mut entry = fixture_entry("lease_conflict_task_acquire_version_mismatch").clone();
    entry.nats.as_mut().unwrap()["data_reason"] = Json::Null;
    entry.http.as_mut().unwrap()["message_prefix"] = Json::Null;
    for observed in [probe_nats(&entry).await, probe_http(&entry).await] {
        assert_eq!(observed, Observed::ServerError { code: 409 });
        assert_eq!(decision_for(&observed), "reconcile");
    }
}

#[tokio::test]
async fn task_ownership_conflicts_keep_reconcile_on_both_transports() {
    for id in ["lease_conflict_fulfill", "lease_conflict_suspend"] {
        let entry = fixture_entry(id);
        assert_eq!(entry.safe_action, "reconcile");
        for observed in [probe_nats(entry).await, probe_http(entry).await] {
            assert_eq!(decision_for(&observed), "reconcile", "{id}");
        }
    }

    let ambiguous = fixture_entry("unknown_future_error");
    assert_eq!(ambiguous.safe_action, "reconcile");
    for observed in [probe_nats(ambiguous).await, probe_http(ambiguous).await] {
        assert_eq!(decision_for(&observed), "reconcile");
    }
}

fn nats_envelope(kind: &str, status: i32, data: Json) -> String {
    json!({
        "kind": kind,
        "head": {"corrId": "@echo", "status": status, "version": VERSION},
        "data": data,
    })
    .to_string()
}

struct WorkerHarness {
    fallback: Arc<LocalNetwork>,
    transport: Arc<Transport>,
    promises: PromiseClient,
}

impl WorkerHarness {
    fn new() -> Self {
        let fallback = Arc::new(LocalNetwork::new());
        let transport = Arc::new(Transport::new(fallback.clone(), "test"));
        let promises = PromiseClient::new(transport.clone());
        Self {
            fallback,
            transport,
            promises,
        }
    }

    async fn create_task(&self, id: &str, fn_name: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name),
            )
            .await
            .expect("create task");
    }

    async fn create_corrupt_task(&self, id: &str, fn_name: &str) {
        self.promises
            .create(
                CreateOptions::new(id, i64::MAX)
                    .param(Value {
                        headers: None,
                        data: Some("bm90IGpzb24".to_owned()),
                    })
                    .tag("workflow:target", "nats://workers.test")
                    .tag("workflow:fn", fn_name)
                    .tag(durable_nats_sdk::durable::ARGS_TAG, "digest"),
            )
            .await
            .expect("create corrupt task");
    }

    async fn version(&self, id: &str) -> i32 {
        let response = self
            .transport
            .send("task.get", json!({"id": id}))
            .await
            .expect("task.get");
        response.data["task"]["version"]
            .as_i64()
            .expect("task version") as i32
    }

    async fn task_state(&self, id: &str) -> String {
        match self.transport.send("task.get", json!({"id": id})).await {
            Ok(response) => response.data["task"]["state"]
                .as_str()
                .unwrap_or("unknown")
                .to_owned(),
            Err(ClientError::ServerError { code: 404, .. }) => "missing".to_owned(),
            Err(error) => panic!("task.get failed: {error:?}"),
        }
    }

    async fn promise_state(&self, id: &str) -> String {
        match self.promises.get(id).await {
            Ok(promise) => promise.state,
            Err(ClientError::ServerError { code: 404, .. }) => "missing".to_owned(),
            Err(error) => panic!("promise.get failed: {error:?}"),
        }
    }
}

struct HybridNetwork {
    target_kind: &'static str,
    target: Arc<dyn Network>,
    fallback: Arc<LocalNetwork>,
    target_after: usize,
    target_limit: Option<usize>,
    seen_target: AtomicUsize,
    target_hits: AtomicUsize,
    requests: Mutex<Vec<Json>>,
    target_requests: Mutex<Vec<Json>>,
}

impl HybridNetwork {
    fn new(
        target_kind: &'static str,
        target: Arc<dyn Network>,
        fallback: Arc<LocalNetwork>,
        target_after: usize,
        target_limit: Option<usize>,
    ) -> Self {
        Self {
            target_kind,
            target,
            fallback,
            target_after,
            target_limit,
            seen_target: AtomicUsize::new(0),
            target_hits: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            target_requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<Json> {
        self.requests.lock().unwrap().clone()
    }

    fn target_requests(&self) -> Vec<Json> {
        self.target_requests.lock().unwrap().clone()
    }

    fn with_limit(mut self, target_limit: Option<usize>) -> Self {
        self.target_limit = target_limit;
        self
    }
}

#[async_trait]
impl Network for HybridNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Json = serde_json::from_str(&request_json)?;
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        self.requests.lock().unwrap().push(request.clone());
        if kind == self.target_kind {
            let seen = self.seen_target.fetch_add(1, Ordering::SeqCst);
            if seen >= self.target_after
                && self
                    .target_limit
                    .is_none_or(|target_limit| seen < target_limit)
            {
                self.target_hits.fetch_add(1, Ordering::SeqCst);
                self.target_requests.lock().unwrap().push(request);
                return self.target.send(request_json).await;
            }
        }
        self.fallback.send(request_json).await
    }

    async fn subscribe(
        &self,
        subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        self.fallback.subscribe(subject).await
    }

    fn new_inbox(&self) -> String {
        self.fallback.new_inbox()
    }
}

struct WorkerRun {
    result: Result<()>,
    handler_calls: usize,
    deliveries: usize,
    releases: usize,
    fulfills: usize,
    request_kinds: Vec<String>,
    target_hits: usize,
    target_requests: Vec<Json>,
    task_state: String,
    promise_state: String,
}

#[allow(clippy::too_many_arguments)]
async fn run_worker(
    harness: &WorkerHarness,
    registry: Arc<Registry>,
    id: &str,
    handler_calls: Arc<AtomicUsize>,
    target_kind: &'static str,
    target: Arc<dyn Network>,
    target_after: usize,
    max_deliveries: usize,
) -> WorkerRun {
    run_worker_with_limit(
        harness,
        registry,
        id,
        handler_calls,
        target_kind,
        target,
        target_after,
        max_deliveries,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_worker_with_limit(
    harness: &WorkerHarness,
    registry: Arc<Registry>,
    id: &str,
    handler_calls: Arc<AtomicUsize>,
    target_kind: &'static str,
    target: Arc<dyn Network>,
    target_after: usize,
    max_deliveries: usize,
    target_limit: Option<usize>,
) -> WorkerRun {
    let hybrid = Arc::new(
        HybridNetwork::new(
            target_kind,
            target,
            harness.fallback.clone(),
            target_after,
            None,
        )
        .with_limit(target_limit),
    );
    let transport = Arc::new(Transport::new(hybrid.clone(), "test"));
    let mut result = Ok(());
    let mut deliveries = 0;
    for _ in 0..max_deliveries.max(1) {
        let version = harness.version(id).await;
        let before = hybrid.requests().len();
        result = process_task(
            registry.clone(),
            transport.clone(),
            id,
            version,
            "pid",
            1000,
            Arc::new(DependencyMap::new()),
        )
        .await;
        deliveries += 1;
        let requests = hybrid.requests();
        let released = requests[before..]
            .iter()
            .any(|request| request["kind"] == "task.release");
        if !released {
            break;
        }
    }
    let requests = hybrid.requests();
    WorkerRun {
        result,
        handler_calls: handler_calls.load(Ordering::SeqCst),
        deliveries,
        releases: requests
            .iter()
            .filter(|request| request["kind"] == "task.release")
            .count(),
        fulfills: requests
            .iter()
            .filter(|request| request["kind"] == "task.fulfill")
            .count(),
        request_kinds: requests
            .iter()
            .filter_map(|request| request["kind"].as_str().map(str::to_owned))
            .collect(),
        target_hits: hybrid.target_hits.load(Ordering::SeqCst),
        target_requests: hybrid.target_requests(),
        task_state: harness.task_state(id).await,
        promise_state: harness.promise_state(id).await,
    }
}

fn registry_ok(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |_ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_now(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = ctx.now().await?;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_step(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = ctx.step("child", Vec::new()).await?;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_sleep(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |_ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(700)).await;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_failing(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        move |_ctx, _args| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::Rejected("boom".to_owned()))
            }
        },
        RetryPolicy {
            max_attempts: 2,
            base_delay_ms: 0,
            max_delay_ms: 0,
            multiplier: 1.0,
            policy_id: None,
        },
    );
    Arc::new(registry)
}

fn registry_inline_step(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| async move {
        let _ = ctx.step("child", Vec::new()).await?;
        Ok(Value::default())
    });
    registry.register("child", move |ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let _ = ctx.now().await?;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_version(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register("wf", move |ctx, _args| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            ctx.version("change", 1).await?;
            Ok(Value::default())
        }
    });
    Arc::new(registry)
}

fn registry_non_idempotent_ok(calls: Arc<AtomicUsize>) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_options(
        "wf",
        move |_ctx, _args| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Value::default())
            }
        },
        RegistrationOptions::new().not_idempotent(),
    );
    Arc::new(registry)
}

fn registry_with_policy(calls: Arc<AtomicUsize>, policy: RetryPolicy) -> Arc<Registry> {
    let mut registry = Registry::new();
    registry.register_with_policy(
        "wf",
        move |_ctx, _args| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::Rejected("boom".to_owned()))
            }
        },
        policy,
    );
    Arc::new(registry)
}

fn nats_target(reply: ReplySpec) -> Arc<dyn Network> {
    Arc::new(StaticNetwork::new(reply))
}

struct HttpTarget {
    network: Arc<dyn Network>,
    _server: TestServer,
}

async fn http_target(status: u16, body: String, timeout_ms: u64) -> HttpTarget {
    let server = serve_repeating(status, body).await;
    let network = Arc::new(ConnectNetwork::with_timeout(
        "nats://127.0.0.1:1",
        "test",
        server.url.clone(),
        Duration::from_millis(timeout_ms),
    ));
    HttpTarget {
        network,
        _server: server,
    }
}

fn entry(id: &str) -> &'static Entry {
    fixture()
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("missing fixture entry {id}"))
}

#[tokio::test]
async fn worker_unknown_future_reply_stops_without_release_on_nats() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-unknown-nats", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.create",
        418,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-unknown-nats",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.deliveries, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_unknown_connect_code_stops_without_release_on_http() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-unknown-http", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        400,
        json!({"code": "future_code", "message": "future"}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-unknown-http",
        calls.clone(),
        "promise.create",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_unrecognized_status_on_promise_settle_does_not_run_handler_again() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-settle-status", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.settle",
        418,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-settle-status",
        calls.clone(),
        "promise.settle",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_unrecognized_5xx_on_promise_create_does_not_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-create-599", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.create",
        599,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-create-599",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_task_acquire_unrecognized_status_does_not_run_handler() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-acquire-status", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let data = json!({
        "task": task_json("wf-acquire-status", 1),
        "promise": worker_promise_json("wf-acquire-status", "wf"),
    });
    let target = nats_target(ReplySpec::Json(nats_envelope("task.acquire", 299, data)));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-acquire-status",
        calls.clone(),
        "task.acquire",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert!(run.result.is_err());
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
}

#[tokio::test]
async fn worker_task_acquire_unknown_kind_does_not_run_handler() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-acquire-kind", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let data = json!({
        "task": task_json("wf-acquire-kind", 1),
        "promise": worker_promise_json("wf-acquire-kind", "wf"),
    });
    let reply = json!({
        "kind": "future.operation",
        "head": {"corrId": "@echo", "status": 200, "version": VERSION},
        "data": data,
    })
    .to_string();
    let target = nats_target(ReplySpec::Json(reply));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-acquire-kind",
        calls.clone(),
        "task.acquire",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert!(run.result.is_err());
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
}

#[tokio::test]
async fn worker_task_acquire_malformed_body_does_not_run_handler() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-acquire-body", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.acquire",
        200,
        json!({}),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-acquire-body",
        calls.clone(),
        "task.acquire",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert!(matches!(run.result, Err(ClientError::MalformedReply(_))));
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
}

#[tokio::test]
async fn task_suspend_malformed_success_body_is_an_ambiguous_reply() {
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.suspend",
        200,
        json!("not an object"),
    )));
    let transport = Arc::new(Transport::new(target, "test"));
    let error = DurableEngine::new(transport)
        .suspend_task("t", 1, &["child".to_owned()])
        .await
        .expect_err("malformed suspend body must fail");
    assert!(matches!(error, ClientError::MalformedReply(_)));
    assert!(error.is_ambiguous_reply());
}

#[tokio::test]
async fn worker_task_suspend_unrecognized_reply_does_not_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-suspend-unknown", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.suspend",
        302,
        json!({}),
    )));
    let run = run_worker(
        &harness,
        registry_step(calls.clone()),
        "wf-suspend-unknown",
        calls.clone(),
        "task.suspend",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_task_fulfill_unrecognized_status_does_not_report_success() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-fulfill-status", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let data = json!({"promise": promise_json("wf-fulfill-status", "resolved")});
    let target = nats_target(ReplySpec::Json(nats_envelope("task.fulfill", 299, data)));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-fulfill-status",
        calls.clone(),
        "task.fulfill",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert!(run.result.is_err());
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_task_fulfill_malformed_body_does_not_report_success() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-fulfill-body", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.fulfill",
        200,
        json!({}),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-fulfill-body",
        calls.clone(),
        "task.fulfill",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert!(matches!(run.result, Err(ClientError::MalformedReply(_))));
    assert_eq!(run.releases, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_task_release_unrecognized_reply_stops_without_further_mutation() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-release-unknown", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.release",
        418,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry_failing(calls.clone()),
        "wf-release-unknown",
        calls.clone(),
        "task.release",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.deliveries, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.target_hits, 1);
    assert!(run.result.is_err());
}

#[tokio::test]
async fn worker_task_heartbeat_unrecognized_reply_stops_heartbeat_and_fulfillment() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-heartbeat-unknown", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.heartbeat",
        299,
        json!({}),
    )));
    let run = run_worker(
        &harness,
        registry_sleep(calls.clone()),
        "wf-heartbeat-unknown",
        calls.clone(),
        "task.heartbeat",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_task_heartbeat_409_stops_heartbeat_and_fulfillment() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-heartbeat-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.heartbeat",
        409,
        json!("conflict"),
    )));
    let run = run_worker(
        &harness,
        registry_sleep(calls.clone()),
        "wf-heartbeat-409",
        calls.clone(),
        "task.heartbeat",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_heartbeat_fixture_200_is_accepted() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-heartbeat-ok", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.heartbeat",
        200,
        json!({}),
    )));
    let run = run_worker(
        &harness,
        registry_sleep(calls.clone()),
        "wf-heartbeat-ok",
        calls.clone(),
        "task.heartbeat",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert!(run.target_hits >= 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "resolved");
}

#[tokio::test]
async fn worker_missing_task_acquire_runs_no_handler_and_does_not_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-acquire-404", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.acquire",
        404,
        json!("not found"),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-acquire-404",
        calls.clone(),
        "task.acquire",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert!(matches!(
        run.result,
        Err(ClientError::ServerError { code: 404, .. })
    ));
}

#[tokio::test]
async fn worker_lease_conflict_on_fulfill_abandons_without_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-fulfill-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.fulfill",
        409,
        json!("conflict"),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-fulfill-409",
        calls.clone(),
        "task.fulfill",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_lease_conflict_on_suspend_abandons_without_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-suspend-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.suspend",
        409,
        json!("conflict"),
    )));
    let run = run_worker(
        &harness,
        registry_step(calls.clone()),
        "wf-suspend-409",
        calls.clone(),
        "task.suspend",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_corrupt_task_is_rejected_without_running_the_handler() {
    let harness = WorkerHarness::new();
    harness.create_corrupt_task("wf-corrupt", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let data = json!({"promise": promise_json("wf-corrupt", "rejected")});
    let target = nats_target(ReplySpec::Json(nats_envelope("task.fulfill", 200, data)));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-corrupt",
        calls.clone(),
        "task.fulfill",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(
        run.target_requests[0]["data"]["action"]["data"]["state"],
        "rejected"
    );
}

#[tokio::test]
async fn worker_missing_evidence_during_journal_load_finishes_normally() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-journal-404", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        404,
        json!("not found"),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-journal-404",
        calls.clone(),
        "promise.get",
        target,
        1,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "resolved");
}

#[tokio::test]
async fn worker_local_wait_timeout_releases_for_recovery() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-timeout", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::AwaitTimeout);
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-timeout",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_connection_refusal_releases_for_recovery() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-refused", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = HttpTarget {
        network: Arc::new(ConnectNetwork::with_timeout(
            "nats://127.0.0.1:1",
            "test",
            closed_http_url(),
            Duration::from_millis(200),
        )),
        _server: serve_repeating(200, "{}".to_owned()).await,
    };
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-refused",
        calls.clone(),
        "promise.create",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_503_releases_for_recovery() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-503", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        503,
        json!({"code": "unavailable", "message": "try later"}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-http-503",
        calls.clone(),
        "promise.create",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_malformed_input_request_uses_the_application_retry_policy() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-malformed-400", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.settle",
        400,
        json!("bad request"),
    )));
    let policy = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    };
    let run = run_worker(
        &harness,
        registry_with_policy(calls.clone(), policy),
        "wf-malformed-400",
        calls.clone(),
        "promise.settle",
        target,
        0,
        4,
    )
    .await;

    assert_eq!(run.handler_calls, 2);
    assert_eq!(run.deliveries, 2);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "rejected");
}

#[tokio::test]
async fn worker_quota_reply_uses_the_application_retry_policy() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-quota-400", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.create",
        400,
        json!("payload too large"),
    )));
    let policy = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    };
    let run = run_worker(
        &harness,
        registry_with_policy(calls.clone(), policy),
        "wf-quota-400",
        calls.clone(),
        "promise.create",
        target,
        0,
        4,
    )
    .await;

    assert_eq!(run.handler_calls, 2);
    assert_eq!(run.deliveries, 2);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "rejected");
}

#[tokio::test]
async fn worker_nats_no_responder_is_infrastructure_and_releases() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-no-responder", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::ServerError {
        code: 503,
        message: "no responders".to_owned(),
    });
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-no-responder",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_local_timeout_releases_for_recovery() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-timeout", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let server = serve_stalled().await;
    let target = HttpTarget {
        network: Arc::new(ConnectNetwork::with_timeout(
            "nats://127.0.0.1:1",
            "test",
            server.url.clone(),
            Duration::from_millis(50),
        )),
        _server: server,
    };
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-http-timeout",
        calls.clone(),
        "promise.create",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_missing_task_acquire_runs_no_handler() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-acquire-404", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        404,
        json!({"code": "not_found", "message": "not found"}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-http-acquire-404",
        calls.clone(),
        "task.acquire",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert!(matches!(
        run.result,
        Err(ClientError::ServerError { code: 404, .. })
    ));
}

#[tokio::test]
async fn worker_http_lease_conflict_on_fulfill_abandons_without_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-fulfill-409", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        409,
        json!({"code": "already_exists", "message": "conflict"}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-http-fulfill-409",
        calls.clone(),
        "task.fulfill",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_malformed_input_request_uses_the_application_retry_policy() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-400", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        400,
        json!({"code": "invalid_argument", "message": "bad request"}).to_string(),
        5000,
    )
    .await;
    let policy = RetryPolicy {
        max_attempts: 2,
        base_delay_ms: 0,
        max_delay_ms: 0,
        multiplier: 1.0,
        policy_id: None,
    };
    let run = run_worker(
        &harness,
        registry_with_policy(calls.clone(), policy),
        "wf-http-400",
        calls.clone(),
        "promise.settle",
        target.network.clone(),
        0,
        4,
    )
    .await;

    assert_eq!(run.handler_calls, 2);
    assert_eq!(run.deliveries, 2);
    assert_eq!(run.releases, 1);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "rejected");
}

#[tokio::test]
async fn worker_http_unknown_kind_body_is_ambiguous() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-kind", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(200, json!([1, 2, 3]).to_string(), 5000).await;
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-http-kind",
        calls.clone(),
        "promise.create",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_http_corrupt_task_is_rejected_without_running_the_handler() {
    let harness = WorkerHarness::new();
    harness.create_corrupt_task("wf-http-corrupt", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        200,
        json!({"promise": promise_json("wf-http-corrupt", "rejected")}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-http-corrupt",
        calls.clone(),
        "task.fulfill",
        target.network.clone(),
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
}

#[tokio::test]
async fn worker_http_journal_404_finishes_normally() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-http-journal", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = http_target(
        404,
        json!({"code": "not_found", "message": "not found"}).to_string(),
        5000,
    )
    .await;
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-http-journal",
        calls.clone(),
        "promise.get",
        target.network.clone(),
        1,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "resolved");
}

#[tokio::test]
async fn worker_http_no_responder_is_not_a_worker_operation() {
    let entry = entry("unavailable_engine_nats_no_responder");
    assert!(entry.http.is_none());
}

#[derive(Clone, Copy, Debug)]
enum Operation {
    Acquire,
    Heartbeat,
    Suspend,
    Fulfill,
    Release,
    PromiseSettle,
    PromiseCreate,
    PromiseGet,
}

impl Operation {
    const ALL: [Operation; 8] = [
        Operation::Acquire,
        Operation::Heartbeat,
        Operation::Suspend,
        Operation::Fulfill,
        Operation::Release,
        Operation::PromiseSettle,
        Operation::PromiseCreate,
        Operation::PromiseGet,
    ];

    fn kind(self) -> &'static str {
        match self {
            Operation::Acquire => "task.acquire",
            Operation::Heartbeat => "task.heartbeat",
            Operation::Suspend => "task.suspend",
            Operation::Fulfill => "task.fulfill",
            Operation::Release => "task.release",
            Operation::PromiseSettle => "promise.settle",
            Operation::PromiseCreate => "promise.create",
            Operation::PromiseGet => "promise.get",
        }
    }

    fn nats_valid_data(self) -> Json {
        match self {
            Operation::Acquire => json!({
                "task": task_json("op", 1),
                "promise": promise_json("op", "pending"),
            }),
            Operation::Heartbeat | Operation::Suspend | Operation::Release => json!({}),
            Operation::Fulfill => json!({"promise": promise_json("op", "resolved")}),
            Operation::PromiseSettle | Operation::PromiseCreate | Operation::PromiseGet => {
                json!({"promise": promise_json("op", "pending")})
            }
        }
    }

    fn nats_bad_body(self) -> Json {
        match self {
            Operation::Acquire
            | Operation::Fulfill
            | Operation::PromiseSettle
            | Operation::PromiseCreate
            | Operation::PromiseGet => json!({}),
            Operation::Heartbeat | Operation::Suspend | Operation::Release => json!("bad"),
        }
    }

    fn http_valid_body(self) -> Json {
        match self {
            Operation::Acquire => json!({
                "task": task_json("op", 1),
                "promise": promise_json("op", "pending"),
            }),
            Operation::Heartbeat | Operation::Suspend | Operation::Release => {
                json!({"status": 200})
            }
            Operation::Fulfill => json!({"promise": promise_json("op", "resolved")}),
            Operation::PromiseSettle | Operation::PromiseCreate | Operation::PromiseGet => {
                json!({"promise": promise_json("op", "pending")})
            }
        }
    }

    fn http_bad_object(self) -> Json {
        match self {
            Operation::Heartbeat | Operation::Suspend | Operation::Release => json!([1, 2, 3]),
            _ => json!({}),
        }
    }

    async fn call(self, transport: Arc<Transport>) -> Result<()> {
        let promises = PromiseClient::new(transport.clone());
        match self {
            Operation::Acquire => task_acquire(&transport, "op", 1, "pid", 1000)
                .await
                .map(|_| ()),
            Operation::Heartbeat => {
                task_heartbeat(
                    &transport,
                    "pid",
                    vec![HeartbeatItem {
                        id: "op".to_owned(),
                        version: 1,
                    }],
                )
                .await
            }
            Operation::Suspend => DurableEngine::new(transport)
                .suspend_task("op", 1, &["child".to_owned()])
                .await
                .map(|_| ()),
            Operation::Fulfill => task_fulfill(&transport, "op", 1, "resolved", Value::default())
                .await
                .map(|_| ()),
            Operation::Release => {
                durable_nats_sdk::promises::task_release(&transport, "op", 1).await
            }
            Operation::PromiseSettle => promises.resolve("op", Value::default()).await.map(|_| ()),
            Operation::PromiseCreate => promises
                .create(CreateOptions::new("op", i64::MAX))
                .await
                .map(|_| ()),
            Operation::PromiseGet => promises.get("op").await.map(|_| ()),
        }
    }
}

fn nats_transport(reply: String) -> Arc<Transport> {
    Arc::new(Transport::new(
        Arc::new(StaticNetwork::new(ReplySpec::Json(reply))),
        "test",
    ))
}

fn unknown_kind_reply(kind: &str, status: i32, data: Json) -> String {
    json!({
        "kind": kind,
        "head": {"corrId": "@echo", "status": status, "version": VERSION},
        "data": data,
    })
    .to_string()
}

#[tokio::test]
async fn every_worker_operation_rejects_unrecognized_nats_replies() {
    for operation in Operation::ALL {
        for status in [299, 302, 418, 599] {
            let reply = nats_envelope(operation.kind(), status, operation.nats_valid_data());
            let error = operation
                .call(nats_transport(reply))
                .await
                .expect_err("unrecognized status must fail");
            assert!(
                error.is_ambiguous_reply(),
                "{} status {status}: {error:?}",
                operation.kind()
            );
        }

        let unknown = unknown_kind_reply("future.operation", 200, operation.nats_valid_data());
        let error = operation
            .call(nats_transport(unknown))
            .await
            .expect_err("unknown kind must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} unknown kind: {error:?}",
            operation.kind()
        );

        let other = if operation.kind() == "task.heartbeat" {
            "promise.get"
        } else {
            "task.heartbeat"
        };
        let wrong = unknown_kind_reply(other, 200, operation.nats_valid_data());
        let error = operation
            .call(nats_transport(wrong))
            .await
            .expect_err("wrong operation kind must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} wrong kind: {error:?}",
            operation.kind()
        );

        let bad = nats_envelope(operation.kind(), 200, operation.nats_bad_body());
        let error = operation
            .call(nats_transport(bad))
            .await
            .expect_err("malformed body must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} bad body: {error:?}",
            operation.kind()
        );
    }
}

#[tokio::test]
async fn every_worker_operation_rejects_unrecognized_http_replies() {
    for operation in Operation::ALL {
        let unknown_code = http_target(
            400,
            json!({"code": "future_code", "message": "future"}).to_string(),
            5000,
        )
        .await;
        let error = operation
            .call(Arc::new(Transport::new(
                unknown_code.network.clone(),
                "test",
            )))
            .await
            .expect_err("unknown Connect code must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} unknown code: {error:?}",
            operation.kind()
        );

        let unknown_status = http_target(
            418,
            json!({"code": "invalid_argument", "message": "teapot"}).to_string(),
            5000,
        )
        .await;
        let error = operation
            .call(Arc::new(Transport::new(
                unknown_status.network.clone(),
                "test",
            )))
            .await
            .expect_err("unknown HTTP status must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} HTTP 418: {error:?}",
            operation.kind()
        );

        let bad_object = http_target(200, operation.http_bad_object().to_string(), 5000).await;
        let error = operation
            .call(Arc::new(Transport::new(bad_object.network.clone(), "test")))
            .await
            .expect_err("malformed HTTP body must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} HTTP bad object: {error:?}",
            operation.kind()
        );

        for status in [299, 302] {
            let mut body = operation.http_valid_body();
            body["status"] = json!(status);
            let inline = http_target(200, body.to_string(), 5000).await;
            let error = operation
                .call(Arc::new(Transport::new(inline.network.clone(), "test")))
                .await
                .expect_err("unrecognized inline status must fail");
            assert!(
                error.is_ambiguous_reply(),
                "{} inline {status}: {error:?}",
                operation.kind()
            );
        }

        let http_599 = http_target(
            599,
            json!({"code": "internal", "message": "future"}).to_string(),
            5000,
        )
        .await;
        let error = operation
            .call(Arc::new(Transport::new(http_599.network.clone(), "test")))
            .await
            .expect_err("HTTP 599 must fail");
        assert!(
            error.is_ambiguous_reply(),
            "{} HTTP 599: {error:?}",
            operation.kind()
        );
    }
}

#[tokio::test]
async fn worker_unrecognized_journal_reply_runs_no_handler_and_does_not_release() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-journal-unknown", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        418,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-journal-unknown",
        calls.clone(),
        "promise.get",
        target,
        1,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_unrecognized_inline_step_settle_does_not_reject_the_child() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-inline-unknown", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.settle",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry_inline_step(calls.clone()),
        "wf-inline-unknown",
        calls.clone(),
        "promise.settle",
        target,
        0,
        1,
        Some(1),
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(
        harness.promise_state("wf-inline-unknown/0").await,
        "pending"
    );
}

#[tokio::test]
async fn task_acquire_409_remains_a_server_error_not_a_lease_type() {
    let network = Arc::new(StaticNetwork::new(ReplySpec::Json(nats_envelope(
        "task.acquire",
        409,
        json!("conflict"),
    ))));
    let transport = Arc::new(Transport::new(network, "test"));
    let error = task_acquire(&transport, "t", 1, "pid", 1000)
        .await
        .expect_err("409 must fail");
    assert!(matches!(error, ClientError::ServerError { code: 409, .. }));
}

#[tokio::test]
async fn known_4xx_replies_share_the_server_error_type() {
    for status in [400, 404, 409, 422, 501] {
        let network = Arc::new(StaticNetwork::new(ReplySpec::Json(nats_envelope(
            "promise.get",
            status,
            json!("error"),
        ))));
        let transport = Arc::new(Transport::new(network, "test"));
        let error = PromiseClient::new(transport)
            .get("p")
            .await
            .expect_err("4xx must fail");
        assert!(
            matches!(error, ClientError::ServerError { code, .. } if code == status),
            "status {status}: {error:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn task_fulfill_retries_a_recognized_503_five_times() {
    let network = Arc::new(StaticNetwork::new(ReplySpec::ServerError {
        code: 503,
        message: "cas exhausted".to_owned(),
    }));
    let transport = Arc::new(Transport::new(network.clone(), "test"));
    let error = task_fulfill(&transport, "t", 1, "resolved", Value::default())
        .await
        .expect_err("503 must fail after retries");
    assert!(matches!(error, ClientError::ServerError { code: 503, .. }));
    assert_eq!(network.hits(), 6);
}

fn assert_no_recovery_writes(run: &WorkerRun) {
    assert_no_task_recovery_writes(run);
    assert!(
        !run.request_kinds
            .iter()
            .any(|request| request == "promise.settle"),
        "unexpected promise.settle after an ambiguous reply: {:?}",
        run.request_kinds
    );
}

fn assert_no_task_recovery_writes(run: &WorkerRun) {
    for kind in ["task.fulfill", "task.release", "task.halt"] {
        assert!(
            !run.request_kinds.iter().any(|request| request == kind),
            "unexpected {kind} after an ambiguous reply: {:?}",
            run.request_kinds
        );
    }
}

#[tokio::test]
async fn reply_with_a_different_corr_id_is_an_ambiguous_reply() {
    let reply = json!({
        "kind": "promise.get",
        "head": {"corrId": "another-request", "status": 200, "version": VERSION},
        "data": {"promise": promise_json("p", "pending")},
    })
    .to_string();
    let transport = nats_transport(reply);

    let error = transport
        .send("promise.get", json!({"id": "p"}))
        .await
        .expect_err("a reply for another request must not be accepted");

    assert!(matches!(error, ClientError::MalformedReply(_)), "{error:?}");
    assert!(error.is_ambiguous_reply(), "{error:?}");
}

#[tokio::test]
async fn status_300_is_success_only_for_task_suspend() {
    for operation in Operation::ALL {
        let reply = nats_envelope(operation.kind(), 300, operation.nats_valid_data());
        if matches!(operation, Operation::Suspend) {
            operation
                .call(nats_transport(reply))
                .await
                .expect("task.suspend 300 is a successful preload reply");
        } else {
            let error = operation
                .call(nats_transport(reply))
                .await
                .expect_err("300 is not a success status for this operation");
            assert!(
                error.is_ambiguous_reply(),
                "{} status 300: {error:?}",
                operation.kind()
            );
        }
    }
}

#[tokio::test]
async fn worker_task_fulfill_300_is_ambiguous_and_does_not_report_success() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-fulfill-300", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.fulfill",
        300,
        json!({"promise": promise_json("wf-fulfill-300", "resolved")}),
    )));
    let run = run_worker(
        &harness,
        registry_ok(calls.clone()),
        "wf-fulfill-300",
        calls.clone(),
        "task.fulfill",
        target,
        0,
        1,
    )
    .await;

    let error = run
        .result
        .as_ref()
        .expect_err("300 must not report success");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 1);
    assert_eq!(run.promise_state, "pending");
}

#[tokio::test]
async fn worker_promise_settle_300_does_not_settle_the_child_or_root() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-settle-300", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.settle",
        300,
        json!({"promise": promise_json("wf-settle-300/0", "resolved")}),
    )));
    let run = run_worker(
        &harness,
        registry_now(calls.clone()),
        "wf-settle-300",
        calls.clone(),
        "promise.settle",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
    assert_eq!(
        run.request_kinds
            .iter()
            .filter(|kind| kind.as_str() == "promise.settle")
            .count(),
        1
    );
}

#[tokio::test]
async fn http_200_non_json_body_is_malformed_not_a_network_error() {
    let server = serve_repeating(200, "not-json".to_owned()).await;
    let transport = connect_transport(server.url.clone(), 5000);

    let error = transport
        .send("promise.get", json!({"id": "p"}))
        .await
        .expect_err("a non-JSON success body must fail");
    drop(server);

    assert!(matches!(error, ClientError::MalformedReply(_)), "{error:?}");
    assert!(error.is_ambiguous_reply(), "{error:?}");
}

#[tokio::test]
async fn worker_unrecognized_4xx_suspend_reply_does_not_release_or_spend_an_attempt() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-suspend-418", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry_step(calls.clone());
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "task.suspend",
        418,
        json!("future"),
    )));
    let run = run_worker(
        &harness,
        registry.clone(),
        "wf-suspend-418",
        calls.clone(),
        "task.suspend",
        target,
        0,
        1,
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.deliveries, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
    assert_eq!(registry.retry_attempt("wf-suspend-418"), 0);
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_ambiguous_version_marker_read_is_not_a_retryable_failure() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-version-read", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry_version(calls.clone());
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry.clone(),
        "wf-version-read",
        calls.clone(),
        "promise.get",
        target,
        2,
        1,
        Some(3),
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(
        run.target_requests[0]["data"]["id"],
        "wf-version-read/version/change"
    );
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
    assert_eq!(registry.retry_attempt("wf-version-read"), 0);
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_ambiguous_version_marker_create_is_not_a_retryable_failure() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-version-create", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry_version(calls.clone());
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.create",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry.clone(),
        "wf-version-create",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
        Some(1),
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(
        run.target_requests[0]["data"]["id"],
        "wf-version-create/version/change"
    );
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
    assert_eq!(registry.retry_attempt("wf-version-create"), 0);
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_ambiguous_version_marker_resolve_is_not_a_retryable_failure() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-version-resolve", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry_version(calls.clone());
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.settle",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry.clone(),
        "wf-version-resolve",
        calls.clone(),
        "promise.settle",
        target,
        0,
        1,
        Some(1),
    )
    .await;

    assert_eq!(run.handler_calls, 1);
    assert_eq!(run.target_hits, 1);
    assert_eq!(
        run.target_requests[0]["data"]["id"],
        "wf-version-resolve/version/change"
    );
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.promise_state, "pending");
    assert_eq!(registry.retry_attempt("wf-version-resolve"), 0);
    assert_eq!(
        run.request_kinds
            .iter()
            .filter(|kind| kind.as_str() == "promise.settle")
            .count(),
        1
    );
    assert_no_task_recovery_writes(&run);
}

#[tokio::test]
async fn ambiguous_handler_result_is_not_replaced_by_an_unconsumed_journal_error() {
    let transport = Arc::new(Transport::new(Arc::new(LocalNetwork::new()), "test"));
    let promises = PromiseClient::new(transport.clone());
    for seq in 0..2 {
        promises
            .create(CreateOptions::new(format!("parent/{seq}"), i64::MAX))
            .await
            .expect("create stored child");
    }
    let cache = EffectsCache::new();
    let engine = DurableEngine::new(transport);
    assert_eq!(engine.load_cache("parent", &cache).await.unwrap(), 2);
    let sequencer = ChildIdSequencer::new();
    let (seq, _) = sequencer.claim("parent").await;
    assert_eq!(seq, 0);
    sequencer.mark_ambiguous();

    let returned =
        ensure_journal_consumed(Ok(Value::default()), "parent", &cache, &sequencer).await;
    assert!(returned.is_ok(), "{returned:?}");

    let returned: Result<Value> = ensure_journal_consumed(
        Err(ClientError::ServerError {
            code: 418,
            message: "future".to_owned(),
        }),
        "parent",
        &cache,
        &sequencer,
    )
    .await;
    let error = returned.expect_err("the original ambiguous reply must remain");
    assert!(error.is_ambiguous_reply(), "{error:?}");
}

#[tokio::test]
async fn task_acquire_success_without_promise_is_a_malformed_reply() {
    let reply = nats_envelope("task.acquire", 200, json!({"task": task_json("t", 1)}));
    let transport = nats_transport(reply);

    let error = task_acquire(&transport, "t", 1, "pid", 1000)
        .await
        .expect_err("a task.acquire reply without a promise must fail");

    assert!(matches!(error, ClientError::MalformedReply(_)), "{error:?}");
    assert!(error.is_ambiguous_reply(), "{error:?}");
}

#[tokio::test]
async fn worker_unrecognized_task_promise_read_runs_no_handler_and_no_mutation() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-task-read", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry_ok(calls.clone()),
        "wf-task-read",
        calls.clone(),
        "promise.get",
        target,
        0,
        1,
        Some(1),
    )
    .await;

    let error = run
        .result
        .as_ref()
        .expect_err("the ambiguous read must fail");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.deliveries, 1);
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.request_kinds, vec!["promise.get"]);
    assert_eq!(run.promise_state, "pending");
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_unrecognized_inflight_marker_write_leaves_task_for_reconciliation() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-inflight-write", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.create",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry_non_idempotent_ok(calls.clone()),
        "wf-inflight-write",
        calls.clone(),
        "promise.create",
        target,
        0,
        1,
        Some(1),
    )
    .await;

    let error = run
        .result
        .as_ref()
        .expect_err("the ambiguous marker write must fail");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(
        run.target_requests[0]["data"]["id"],
        "wf-inflight-write/inflight/0"
    );
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_unrecognized_inflight_marker_probe_is_not_wrapped_as_transient() {
    let harness = WorkerHarness::new();
    harness.create_task("wf-inflight-probe", "wf").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry_non_idempotent_ok(calls.clone()),
        "wf-inflight-probe",
        calls.clone(),
        "promise.get",
        target,
        1,
        1,
        Some(2),
    )
    .await;

    let error = run
        .result
        .as_ref()
        .expect_err("the ambiguous marker probe must fail");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(
        run.target_requests[0]["data"]["id"],
        "wf-inflight-probe/inflight/0"
    );
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
    assert_no_recovery_writes(&run);
}

#[tokio::test]
async fn worker_unrecognized_run_ancestry_reply_leaves_task_unexecuted() {
    let harness = WorkerHarness::new();
    harness
        .promises
        .create(
            CreateOptions::new("wf-ancestry", i64::MAX)
                .tag("workflow:target", "nats://workers.test")
                .tag("workflow:fn", "wf")
                .tag("workflow:branch", "parent-run"),
        )
        .await
        .expect("create legacy child task");
    let calls = Arc::new(AtomicUsize::new(0));
    let target = nats_target(ReplySpec::Json(nats_envelope(
        "promise.get",
        418,
        json!("future"),
    )));
    let run = run_worker_with_limit(
        &harness,
        registry_ok(calls.clone()),
        "wf-ancestry",
        calls.clone(),
        "promise.get",
        target,
        2,
        1,
        Some(3),
    )
    .await;

    let error = run
        .result
        .as_ref()
        .expect_err("the ambiguous ancestry read must fail");
    assert!(error.is_ambiguous_reply(), "{error:?}");
    assert_eq!(run.handler_calls, 0);
    assert_eq!(run.target_hits, 1);
    assert_eq!(run.target_requests[0]["data"]["id"], "parent-run");
    assert_eq!(run.releases, 0);
    assert_eq!(run.fulfills, 0);
    assert_eq!(run.task_state, "acquired");
    assert_eq!(run.promise_state, "pending");
    assert_no_recovery_writes(&run);
}
