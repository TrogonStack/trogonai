//! Engine discovery and opt-in worker admission.
//!
//! The local-broker test requires Docker and the pre-built `durable-nats`
//! binary. Run it with:
//!   cargo test --locked --test engine_discovery_test -- --include-ignored --test-threads=1

use std::collections::{BTreeSet, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::engine::{
    discover_engine, EngineRequirements, ENGINE_INFO_CAPABILITY, ENGINE_INFO_SCOPE,
};
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::worker::{Registry, Worker, WorkerConfig};
use futures::Stream;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn info(capabilities: &[&str]) -> Value {
    json!({
        "protocolVersion": durable_nats_sdk::wire::VERSION,
        "engineVersion": "0.1.0",
        "instanceId": "engine-test-instance",
        "capabilities": capabilities,
        "scope": ENGINE_INFO_SCOPE,
    })
}

enum Reply {
    Envelope { status: i32, data: Value },
    Error(ClientError),
}

struct ScriptedNetwork {
    state: Mutex<ScriptedState>,
}

struct ScriptedState {
    replies: VecDeque<Reply>,
    requests: Vec<Value>,
}

impl ScriptedNetwork {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            state: Mutex::new(ScriptedState {
                replies: replies.into_iter().collect(),
                requests: Vec::new(),
            }),
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().requests.clone()
    }
}

#[async_trait]
impl Network for ScriptedNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: Value = serde_json::from_str(&request_json)?;
        let mut state = self.state.lock().unwrap();
        state.requests.push(request.clone());
        let reply = state
            .replies
            .pop_front()
            .expect("scripted discovery response");
        match reply {
            Reply::Error(error) => Err(error),
            Reply::Envelope { status, data } => Ok(json!({
                "kind": request["kind"],
                "head": {
                    "corrId": request["head"]["corrId"],
                    "status": status,
                    "version": durable_nats_sdk::wire::VERSION,
                },
                "data": data,
            })
            .to_string()),
        }
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        Ok(Box::pin(futures::stream::empty()))
    }

    fn new_inbox(&self) -> String {
        "_INBOX.scripted".to_owned()
    }
}

fn transport(network: Arc<ScriptedNetwork>) -> Arc<Transport> {
    Arc::new(Transport::new(network, "discovery-test"))
}

fn worker(network: Arc<ScriptedNetwork>) -> Worker {
    Worker::new(
        WorkerConfig {
            nats_url: "nats://127.0.0.1:1".to_owned(),
            group: "discovery-test".to_owned(),
            pid: "worker-1".to_owned(),
            ttl: 30_000,
            ..WorkerConfig::default()
        },
        Registry::new(),
        transport(network),
        Arc::new(DependencyMap::new()),
    )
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

async fn serve_http_once(
    status: u16,
    content_type: &'static str,
    body: String,
) -> (String, tokio::task::JoinHandle<String>) {
    let (url, requests) = serve_http_sequence(vec![(status, content_type, body)]).await;
    let request = tokio::spawn(async move {
        requests
            .await
            .expect("HTTP requests")
            .pop()
            .expect("one HTTP request")
    });
    (url, request)
}

async fn serve_http_sequence(
    responses: Vec<(u16, &'static str, String)>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP listener");
    let address = listener.local_addr().expect("HTTP listener address");
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, content_type, body) in responses {
            let (mut socket, _) = listener.accept().await.expect("accept HTTP request");
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !request_complete(&request) {
                let read = socket.read(&mut chunk).await.expect("read HTTP request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
            }

            let reason = match status {
                200 => "OK",
                403 => "Forbidden",
                404 => "Not Found",
                503 => "Service Unavailable",
                _ => "Test Response",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write HTTP response");
            requests.push(String::from_utf8_lossy(&request).into_owned());
        }
        requests
    });
    (format!("http://{address}"), task)
}

fn unavailable_status(error: &ClientError) -> Option<i32> {
    match error {
        ClientError::EngineUnavailable { status, .. } => *status,
        _ => None,
    }
}

#[tokio::test]
async fn discovery_returns_the_responding_instance_contract() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Envelope {
        status: 200,
        data: info(&[ENGINE_INFO_CAPABILITY]),
    }]));

    let discovered = discover_engine(&transport(network)).await?;

    assert_eq!(discovered.protocol_version, durable_nats_sdk::wire::VERSION);
    assert_eq!(discovered.engine_version, "0.1.0");
    assert_eq!(discovered.instance_id, "engine-test-instance");
    assert_eq!(discovered.scope, ENGINE_INFO_SCOPE);
    assert!(discovered.supports(ENGINE_INFO_CAPABILITY));
    assert!(!discovered.supports("engine.recovery.v1"));
    Ok(())
}

#[tokio::test]
async fn client_discovers_over_the_connect_request_path() -> Result<()> {
    let response = info(&[ENGINE_INFO_CAPABILITY]).to_string();
    let (http_url, request) = serve_http_once(200, "application/json", response).await;
    let client = Client::connect(ClientConfig::new("nats://127.0.0.1:1", http_url)).await?;

    let discovered = client.engine_info().await?;

    assert_eq!(discovered.instance_id, "engine-test-instance");
    let request = request.await.expect("HTTP request");
    assert!(request.starts_with("POST /durable_nats.v1.EngineService/Info "));
    Ok(())
}

#[tokio::test]
async fn client_worker_requirements_are_checked_before_nats_connection() -> Result<()> {
    let response = info(&[ENGINE_INFO_CAPABILITY]).to_string();
    let (http_url, _request) = serve_http_once(200, "application/json", response).await;
    let config = ClientConfig::new("nats://127.0.0.1:1", http_url)
        .required_capabilities(["engine.recovery.v1"]);
    let client = Client::connect(config).await?;

    assert_eq!(
        client.engine_requirements().required_capabilities(),
        &BTreeSet::from(["engine.recovery.v1".to_owned()])
    );
    let error = client
        .start_until(std::future::ready(()))
        .await
        .expect_err("missing required capability must stop startup");

    assert!(matches!(error, ClientError::EngineIncompatible { .. }));
    Ok(())
}

#[tokio::test]
async fn legacy_nats_discovery_is_incompatible() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Envelope {
        status: 501,
        data: json!("not implemented"),
    }]));

    let error = discover_engine(&transport(network))
        .await
        .expect_err("legacy engine must be incompatible");

    assert!(matches!(
        error,
        ClientError::EngineIncompatible {
            status: Some(501),
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn legacy_connect_discovery_is_incompatible() -> Result<()> {
    let (http_url, _request) = serve_http_once(404, "text/plain", "not found".to_owned()).await;
    let client = Client::connect(ClientConfig::new("nats://127.0.0.1:1", http_url)).await?;

    let error = client
        .engine_info()
        .await
        .expect_err("legacy Connect engine must be incompatible");

    assert!(matches!(
        error,
        ClientError::EngineIncompatible {
            status: Some(404),
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn discovery_permission_failure_keeps_the_server_status() -> Result<()> {
    let body = json!({"code": "permission_denied", "message": "access denied"}).to_string();
    let (http_url, _request) = serve_http_once(403, "application/json", body).await;
    let client = Client::connect(ClientConfig::new("nats://127.0.0.1:1", http_url)).await?;

    let error = client
        .engine_info()
        .await
        .expect_err("permission failure must remain visible");

    assert!(matches!(error, ClientError::ServerError { code: 403, .. }));
    Ok(())
}

#[tokio::test]
async fn transient_discovery_failure_can_be_retried() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([
        Reply::Envelope {
            status: 503,
            data: json!("temporarily unavailable"),
        },
        Reply::Envelope {
            status: 200,
            data: info(&[ENGINE_INFO_CAPABILITY]),
        },
    ]));
    let network_trait = transport(network.clone());

    let error = discover_engine(&network_trait)
        .await
        .expect_err("first reply is transient");
    assert_eq!(unavailable_status(&error), Some(503));
    assert!(error.is_infrastructure());

    let discovered = discover_engine(&network_trait).await?;
    assert_eq!(discovered.instance_id, "engine-test-instance");
    assert_eq!(network.requests().len(), 2);
    Ok(())
}

#[tokio::test]
async fn transport_failure_retains_the_original_cause() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Error(
        ClientError::ConnectionError("connection refused".to_owned()),
    )]));

    let error = discover_engine(&transport(network))
        .await
        .expect_err("transport failure must remain visible");

    match error {
        ClientError::EngineUnavailable { status, cause, .. } => {
            assert_eq!(status, None);
            assert!(matches!(
                cause.as_deref(),
                Some(ClientError::ConnectionError(message)) if message == "connection refused"
            ));
        }
        other => panic!("unexpected error: {other}"),
    }
    Ok(())
}

#[tokio::test]
async fn worker_defaults_do_not_probe_discovery() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([]));
    let worker = worker(network.clone());

    worker.admit().await?;

    assert!(network.requests().is_empty());
    assert!(worker.engine_info().is_none());
    Ok(())
}

#[tokio::test]
async fn required_capability_gates_worker_before_nats_connection() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Envelope {
        status: 200,
        data: info(&[]),
    }]));
    let worker = worker(network).with_required_capabilities(["engine.recovery.v1"]);

    let error = worker
        .start_until(std::future::ready(()))
        .await
        .expect_err("missing required capability must stop startup");

    match error {
        ClientError::EngineIncompatible {
            missing_capabilities,
            engine_info,
            ..
        } => {
            assert_eq!(
                missing_capabilities,
                BTreeSet::from(["engine.recovery.v1".to_owned()])
            );
            assert_eq!(
                engine_info.as_ref().map(|info| info.instance_id.as_str()),
                Some("engine-test-instance")
            );
        }
        other => panic!("unexpected error: {other}"),
    }
    Ok(())
}

#[tokio::test]
async fn optional_capability_does_not_block_worker_admission() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Envelope {
        status: 200,
        data: info(&[]),
    }]));
    let worker = worker(network).with_optional_capabilities(["engine.recovery.v1"]);

    worker.admit().await?;

    assert!(worker.engine_info().is_some());
    assert_eq!(
        worker.missing_optional_capabilities(),
        BTreeSet::from(["engine.recovery.v1".to_owned()])
    );
    Ok(())
}

#[tokio::test]
async fn optional_legacy_engine_does_not_block_worker_admission() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([Reply::Envelope {
        status: 501,
        data: json!("not implemented"),
    }]));
    let worker = worker(network).with_optional_capabilities(["engine.recovery.v1"]);

    worker.admit().await?;

    assert!(worker.engine_info().is_none());
    Ok(())
}

#[tokio::test]
async fn worker_admission_can_retry_the_same_instance_after_a_transient_error() -> Result<()> {
    let network = Arc::new(ScriptedNetwork::new([
        Reply::Envelope {
            status: 503,
            data: json!("temporarily unavailable"),
        },
        Reply::Envelope {
            status: 200,
            data: info(&[ENGINE_INFO_CAPABILITY]),
        },
    ]));
    let worker = worker(network).with_required_capabilities([ENGINE_INFO_CAPABILITY]);

    assert_eq!(
        unavailable_status(&worker.admit().await.expect_err("first attempt")),
        Some(503)
    );
    worker.admit().await?;

    assert!(worker
        .engine_info()
        .is_some_and(|info| info.supports(ENGINE_INFO_CAPABILITY)));
    Ok(())
}

#[tokio::test]
async fn client_startup_can_retry_the_same_instance_after_a_transient_error() -> Result<()> {
    let unavailable = json!({"code": "unavailable", "message": "try later"}).to_string();
    let available = info(&[ENGINE_INFO_CAPABILITY]).to_string();
    let (http_url, requests) = serve_http_sequence(vec![
        (503, "application/json", unavailable),
        (200, "application/json", available),
    ])
    .await;
    let config = ClientConfig::new("nats://127.0.0.1:1", http_url)
        .required_capabilities([ENGINE_INFO_CAPABILITY]);
    let client = Client::connect(config).await?;

    assert_eq!(
        unavailable_status(
            &client
                .start_until(std::future::ready(()))
                .await
                .unwrap_err()
        ),
        Some(503)
    );
    let error = client
        .start_until(std::future::ready(()))
        .await
        .expect_err("admission succeeds before the intentionally bad NATS URL is used");

    assert!(matches!(error, ClientError::ConnectionError(_)));
    let requests = requests.await.expect("HTTP requests");
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|request| request.starts_with("POST /durable_nats.v1.EngineService/Info ")));
    Ok(())
}

#[test]
fn requirement_sets_describe_the_rust_client_and_worker_contract() {
    let requirements = EngineRequirements::new()
        .required([ENGINE_INFO_CAPABILITY])
        .optional(["engine.recovery.v1"]);
    assert_eq!(
        requirements.required_capabilities(),
        &BTreeSet::from([ENGINE_INFO_CAPABILITY.to_owned()])
    );
    assert_eq!(
        requirements.optional_capabilities(),
        &BTreeSet::from(["engine.recovery.v1".to_owned()])
    );
    assert!(durable_nats_sdk::engine::RUST_CLIENT_REQUIRED_CAPABILITIES.is_empty());
    assert_eq!(
        durable_nats_sdk::engine::RUST_WORKER_OPTIONAL_CAPABILITIES,
        &[ENGINE_INFO_CAPABILITY]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn admitted_worker_completes_real_work_on_a_local_broker() -> Result<()> {
    let Some(live) = LiveHarness::start_or_skip(HarnessOptions::from_env()).await else {
        return Ok(());
    };
    let nats_url = live.nats_url().to_owned();
    let http_url = live.http_url();

    let group = "admitted-discovery-worker";
    let config = ClientConfig::new(&nats_url, &http_url)
        .group(group)
        .pid("admitted-discovery-worker");
    let discovered = Client::connect(config.clone()).await?.engine_info().await?;
    assert_eq!(discovered.scope, ENGINE_INFO_SCOPE);
    assert!(discovered.supports(ENGINE_INFO_CAPABILITY));

    let nats_transport = Transport::new(
        Arc::new(durable_nats_sdk::network::NatsNetwork::connect(&nats_url, group).await?),
        group,
    );
    let nats_info = tokio::time::timeout(Duration::from_secs(10), discover_engine(&nats_transport))
        .await
        .expect("NATS discovery timeout")?;
    assert_eq!(nats_info, discovered);

    let mut registry = Registry::new();
    registry.register("answer", |_ctx, _args| async move {
        durable_nats_sdk::codec::encode(&42_i64)
    });
    let transport = Arc::new(Transport::new(
        Arc::new(
            durable_nats_sdk::connect_network::ConnectNetwork::with_timeout(
                &nats_url,
                group,
                &http_url,
                Duration::from_secs(30),
            ),
        ),
        group,
    ));
    let worker = Arc::new(
        Worker::new(
            WorkerConfig {
                nats_url: nats_url.clone(),
                group: group.to_owned(),
                pid: "admitted-discovery-worker".to_owned(),
                ttl: 30_000,
                ..WorkerConfig::default()
            },
            registry,
            transport,
            Arc::new(DependencyMap::new()),
        )
        .with_required_capabilities([ENGINE_INFO_CAPABILITY])
        .with_optional_capabilities(["engine.recovery.v1"]),
    );
    let shutdown = Arc::new(Notify::new());
    let worker_task = {
        let worker = worker.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            worker
                .start_until(async move { shutdown.notified().await })
                .await
        })
    };

    tokio::time::sleep(Duration::from_millis(500)).await;

    let client = Client::connect(config).await?;
    let handle = client
        .workflows()
        .start("admitted-discovery-real-work", "answer", &json!({}))
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("workflow result timeout")?;
    let answer: i64 = durable_nats_sdk::codec::decode(&result)?.expect("answer value");
    assert_eq!(answer, 42);

    shutdown.notify_waiters();
    tokio::time::timeout(Duration::from_secs(10), worker_task)
        .await
        .expect("worker shutdown timeout")
        .expect("worker task")?;
    assert!(worker
        .engine_info()
        .is_some_and(|info| info.supports(ENGINE_INFO_CAPABILITY)));

    live.close().await.expect("live harness cleanup");
    Ok(())
}
