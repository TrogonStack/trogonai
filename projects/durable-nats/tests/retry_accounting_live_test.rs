//! Live worker-replacement and lease-loss evidence for durable retry
//! accounting.
//!
//! Requires Docker and an explicit opt-in:
//!
//!   DURABLE_NATS_LIVE_REQUIRED=1 cargo test --test retry_accounting_live_test \
//!     -- --ignored --test-threads=1

use std::time::Duration;

use async_nats::HeaderMap;
use durable_nats::protocol::VERSION;
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, Instant};
use trogon_nats::test_support::{published_port, start_tied};

fn live_required() -> bool {
    std::env::var("DURABLE_NATS_LIVE_REQUIRED").is_ok()
}

fn corr() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn nats_request(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data: Value,
) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let envelope = json!({
        "kind": kind,
        "head": {
            "corrId": format!("retry-live-{}", corr()),
            "version": VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    });
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&envelope)?.into(),
    )
    .await?;
    let message = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("NATS reply subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

async fn task_create(nc: &async_nats::Client, origin: &str, id: &str, ttl: i64) -> Value {
    let timeout_at = chrono::Utc::now().timestamp_millis() + 60_000;
    let response = nats_request(
        nc,
        origin,
        "task.create",
        json!({
            "pid": "worker-1",
            "ttl": ttl,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "create", "version": VERSION},
                "data": {
                    "id": id,
                    "timeoutAt": timeout_at,
                    "param": {},
                    "tags": {"workflow:target": "nats://workers/main"}
                }
            }
        }),
    )
    .await
    .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"].clone()
}

async fn task_get(nc: &async_nats::Client, origin: &str, id: &str) -> Value {
    let response = nats_request(nc, origin, "task.get", json!({"id": id}))
        .await
        .unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"].clone()
}

async fn wait_for_task_state(
    nc: &async_nats::Client,
    origin: &str,
    id: &str,
    state: &str,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let task = task_get(nc, origin, id).await;
        if task["state"] == state {
            return task;
        }
        if Instant::now() >= deadline {
            panic!("task {id} did not reach {state}: {task}");
        }
        sleep(Duration::from_millis(25)).await;
    }
}

fn as_i64(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or_else(|| panic!("not an integer: {value}"))
}

fn as_u64(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or_else(|| panic!("not an unsigned integer: {value}"))
}

async fn start_nats() -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::Client,
    String,
)> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nats_url = format!("nats://127.0.0.1:{port}");
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    Ok((container, nc, nats_url))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn replacement_worker_reads_the_retained_retry_envelope() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let (_container, nc, nats_url) = start_nats().await?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = listener.local_addr()?;
    drop(listener);
    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
    let (http_ready_tx, http_ready_rx) = oneshot::channel();
    let nats_server = tokio::spawn(durable_nats::server::serve_with_debug_flag(
        shutdown_rx.clone(),
        nc.clone(),
        js.clone(),
        nats_url,
        durable_nats::protocol::TASK_RETRY_TTL,
        1,
        vec![],
        false,
        durable_nats::debug::DebugMode::default(),
        Some(nats_ready_tx),
    ));
    let http_server = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
        http_addr,
        nc.clone(),
        js,
        kv,
        shutdown_rx,
        durable_nats::debug::DebugMode::default(),
        durable_nats::protocol::TASK_RETRY_TTL,
        Some(http_ready_tx),
    ));
    tokio::time::timeout(Duration::from_secs(10), nats_ready_rx).await??;
    tokio::time::timeout(Duration::from_secs(10), http_ready_rx).await??;

    let origin = "retry-live-replacement";
    let task = task_create(&nc, origin, "run", 5_000).await;
    let version = task["version"].as_i64().unwrap() as i32;

    let response = nats_request(
        &nc,
        origin,
        "task.release",
        json!({
            "id": "run",
            "version": version,
            "retry": {
                "policyId": "policy-live",
                "failureClass": "business",
                "retryAfter": 0
            }
        }),
    )
    .await?;
    assert_eq!(response["head"]["status"], 200, "{response}");

    let retained = task_get(&nc, origin, "run").await;
    assert_eq!(retained["attemptCount"], 1, "{retained}");
    assert_eq!(retained["policyId"], "policy-live", "{retained}");
    assert_eq!(retained["failureClass"], "business", "{retained}");
    let due = as_i64(&retained["nextRetryAt"]);

    let client = reqwest::Client::new();
    let acquired: Value = client
        .post(format!(
            "http://{http_addr}/durable_nats.v1.TaskService/Acquire"
        ))
        .json(&json!({
            "origin": origin,
            "id": "run",
            "version": version,
            "pid": "worker-2",
            "ttl": 5_000
        }))
        .send()
        .await?
        .json()
        .await?;
    let acquired_task = &acquired["task"];
    assert_eq!(as_u64(&acquired_task["attemptCount"]), 1, "{acquired}");
    assert_eq!(acquired_task["policyId"], "policy-live", "{acquired}");
    assert_eq!(acquired_task["failureClass"], "business", "{acquired}");
    assert_eq!(as_i64(&acquired_task["nextRetryAt"]), due, "{acquired}");
    assert_eq!(as_u64(&acquired_task["attempt"]), 2, "{acquired}");

    let released: Value = client
        .post(format!(
            "http://{http_addr}/durable_nats.v1.TaskService/Release"
        ))
        .json(&json!({
            "origin": origin,
            "id": "run",
            "version": acquired_task["version"],
            "retry": {
                "policyId": "policy-live",
                "failureClass": "timeout",
                "retryAfter": 0
            }
        }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(released["status"], 200, "{released}");

    let retained = task_get(&nc, origin, "run").await;
    assert_eq!(retained["attemptCount"], 2, "{retained}");
    assert_eq!(retained["failureClass"], "timeout", "{retained}");

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_server).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_server).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and DURABLE_NATS_LIVE_REQUIRED=1"]
async fn lease_loss_does_not_charge_the_application_retry_budget() -> anyhow::Result<()> {
    if !live_required() {
        eprintln!("skipping; set DURABLE_NATS_LIVE_REQUIRED=1");
        return Ok(());
    }
    let (_container, nc, nats_url) = start_nats().await?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let (ready_tx, ready_rx) = oneshot::channel();
    let server = tokio::spawn(durable_nats::server::serve_with_debug_flag(
        shutdown_rx,
        nc.clone(),
        js,
        nats_url,
        durable_nats::protocol::TASK_RETRY_TTL,
        1,
        vec![],
        false,
        durable_nats::debug::DebugMode::default(),
        Some(ready_tx),
    ));
    tokio::time::timeout(Duration::from_secs(10), ready_rx).await??;

    let origin = "retry-live-lease-loss";
    task_create(&nc, origin, "run", 100).await;

    let pending = wait_for_task_state(&nc, origin, "run", "pending").await;
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(
            pending.get(field).is_none(),
            "{field} must be absent: {pending}"
        );
    }

    let version = pending["version"].as_i64().unwrap() as i32;
    let acquired = nats_request(
        &nc,
        origin,
        "task.acquire",
        json!({"id": "run", "version": version, "pid": "worker-2", "ttl": 5_000}),
    )
    .await?;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;

    let charged = nats_request(
        &nc,
        origin,
        "task.release",
        json!({
            "id": "run",
            "version": version,
            "retry": {
                "policyId": "policy-live",
                "failureClass": "business",
                "retryAfter": 0
            }
        }),
    )
    .await?;
    assert_eq!(charged["head"]["status"], 200, "{charged}");

    let acquired = nats_request(
        &nc,
        origin,
        "task.acquire",
        json!({"id": "run", "version": version, "pid": "worker-3", "ttl": 100}),
    )
    .await?;
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["attemptCount"], 1, "{acquired}");
    let due = as_i64(&acquired["data"]["task"]["nextRetryAt"]);

    let pending = wait_for_task_state(&nc, origin, "run", "pending").await;
    assert_eq!(pending["attemptCount"], 1, "{pending}");
    assert_eq!(pending["policyId"], "policy-live", "{pending}");
    assert_eq!(pending["failureClass"], "business", "{pending}");
    assert_eq!(as_i64(&pending["nextRetryAt"]), due, "{pending}");

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    Ok(())
}
