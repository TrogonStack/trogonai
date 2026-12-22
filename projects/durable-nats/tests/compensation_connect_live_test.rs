//! Durable run compensation over the Connect-RPC and NATS transports.
//!
//! Requires Docker. Run with:
//!   cargo test --locked --test compensation_connect_live_test -- --ignored --test-threads=1

use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use trogon_nats::test_support::{published_port, start_tied};

fn new_corr_id() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn post(
    client: &reqwest::Client,
    base: &str,
    service: &str,
    method: &str,
    body: Value,
) -> (u16, Value) {
    let response = client
        .post(format!("{base}/durable_nats.v1.{service}/{method}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = response.json().await.unwrap_or(Value::Null);
    (status, body)
}

async fn nats_call(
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
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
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
        .ok_or_else(|| anyhow::anyhow!("NATS response subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

async fn create_and_acquire(client: &reqwest::Client, base: &str, origin: &str, id: &str) -> i32 {
    let (status, created) = post(
        client,
        base,
        "PromiseService",
        "Create",
        json!({
            "origin": origin,
            "id": id,
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 3_600_000,
            "param": {"data": "cGFyYW0="},
            "tags": {"workflow:target": "nats://workers"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let (status, acquired) = post(
        client,
        base,
        "TaskService",
        "Acquire",
        json!({"origin": origin, "id": id, "version": 0, "pid": "worker-a", "ttl": 60_000}),
    )
    .await;
    assert_eq!(status, 200, "{acquired}");
    acquired["task"]["version"].as_i64().unwrap() as i32
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn compensation_round_trip_over_connect_and_nats() -> anyhow::Result<()> {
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
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = listener.local_addr()?;
    drop(listener);

    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
    let (http_ready_tx, http_ready_rx) = oneshot::channel();

    let nats_task = tokio::spawn(durable_nats::server::serve_with_debug_flag(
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
    let http_task = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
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

    let base = format!("http://{http_addr}");
    let client = reqwest::Client::new();
    let origin = "compensation-connect";
    let version = create_and_acquire(&client, &base, origin, "run-1").await;
    assert_eq!(version, 1);

    let (status, begun) = post(
        &client,
        &base,
        "CompensationService",
        "Begin",
        json!({
            "origin": origin,
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "recordVersion": 1,
            "originalFailure": {
                "childId": "run-1/charge",
                "value": {"data": "YmlsbGluZyBkZWNsaW5lZA=="}
            },
            "actions": [
                {"actionId": "refund", "targetChildId": "run-1/charge"},
                {"actionId": "release", "targetChildId": "run-1/reserve", "order": 0, "group": "cleanup"}
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "{begun}");
    assert_eq!(begun["created"], true);
    assert_eq!(begun["compensation"]["phase"], "declared");
    assert_eq!(begun["compensation"]["actions"][0]["order"], 1);
    assert_eq!(
        begun["compensation"]["actions"][1]["order"]
            .as_u64()
            .unwrap_or(0),
        0
    );
    assert_eq!(begun["compensation"]["actions"][1]["group"], "cleanup");
    assert!(begun["compensation"]["actions"][0]["compensationChildId"]
        .as_str()
        .unwrap()
        .starts_with("run-1/compensation/"));

    let (status, read) = post(
        &client,
        &base,
        "CompensationService",
        "Get",
        json!({"origin": origin, "id": "run-1"}),
    )
    .await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["compensation"]["id"], "run-1");
    assert!(read.get("created").is_none());

    let (status, refused) = post(
        &client,
        &base,
        "TaskService",
        "Fulfill",
        json!({
            "origin": origin,
            "id": "run-1",
            "version": version,
            "action": {
                "promiseState": "rejected",
                "promiseValue": {"data": "b3JpZ2luYWw=", "headers": {}}
            }
        }),
    )
    .await;
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap_or_default()
            .contains("compensation_open"),
        "{refused}"
    );

    let (status, waiting) = post(
        &client,
        &base,
        "CompensationService",
        "ReportAction",
        json!({
            "origin": origin,
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "actionId": "release",
            "externalWaitId": "approval-7",
            "waitReason": "manual release"
        }),
    )
    .await;
    assert_eq!(status, 200, "{waiting}");
    assert_eq!(waiting["compensation"]["phase"], "waiting");
    assert_eq!(waiting["compensation"]["externalWaitId"], "approval-7");

    let (status, completed) = post(
        &client,
        &base,
        "CompensationService",
        "ReportAction",
        json!({
            "origin": origin,
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "actionId": "release",
            "outcome": "completed"
        }),
    )
    .await;
    assert_eq!(status, 200, "{completed}");
    assert_eq!(completed["compensation"]["phase"], "running");

    let nats_read = nats_call(&nc, origin, "compensation.get", json!({"id": "run-1"})).await?;
    assert_eq!(nats_read["head"]["status"], 200, "{nats_read}");
    assert_eq!(nats_read["data"]["compensation"]["phase"], "running");

    let nats_refund = nats_call(
        &nc,
        origin,
        "compensation.action_report",
        json!({
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "actionId": "refund",
            "outcome": "completed"
        }),
    )
    .await?;
    assert_eq!(nats_refund["head"]["status"], 200, "{nats_refund}");
    assert_eq!(nats_refund["data"]["compensation"]["phase"], "completed");
    assert_eq!(nats_refund["data"]["promise"]["state"], "rejected");
    assert_eq!(
        nats_refund["data"]["promise"]["value"]["data"],
        "YmlsbGluZyBkZWNsaW5lZA=="
    );

    let nats_version = create_and_acquire(&client, &base, origin, "run-nats").await;
    let nats_begin = nats_call(
        &nc,
        origin,
        "compensation.begin",
        json!({
            "id": "run-nats",
            "pid": "worker-a",
            "version": nats_version,
            "recordVersion": 1,
            "originalFailure": {"value": {"data": "ZmFpbGVk"}},
            "actions": [{"actionId": "release", "targetChildId": "run-nats/reserve"}]
        }),
    )
    .await?;
    assert_eq!(nats_begin["head"]["status"], 200, "{nats_begin}");
    assert_eq!(nats_begin["data"]["created"], true);
    let nats_done = nats_call(
        &nc,
        origin,
        "compensation.action_report",
        json!({
            "id": "run-nats",
            "pid": "worker-a",
            "version": nats_version,
            "actionId": "release",
            "outcome": "completed"
        }),
    )
    .await?;
    assert_eq!(nats_done["head"]["status"], 200, "{nats_done}");
    assert_eq!(nats_done["data"]["compensation"]["phase"], "completed");
    let (status, cross_transport) = post(
        &client,
        &base,
        "CompensationService",
        "Get",
        json!({"origin": origin, "id": "run-nats"}),
    )
    .await;
    assert_eq!(status, 200, "{cross_transport}");
    assert_eq!(cross_transport["compensation"]["outcome"], "completed");
    assert_eq!(cross_transport["promise"]["state"], "rejected");

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_task).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn compensation_begin_requires_original_failure_on_both_transports() -> anyhow::Result<()> {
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
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = listener.local_addr()?;
    drop(listener);

    let (shutdown_tx, shutdown_rx) = watch::channel(true);
    let (nats_ready_tx, nats_ready_rx) = oneshot::channel();
    let (http_ready_tx, http_ready_rx) = oneshot::channel();

    let nats_task = tokio::spawn(durable_nats::server::serve_with_debug_flag(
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
    let http_task = tokio::spawn(durable_nats::connectrpc::serve_connectrpc_with_debug_flag(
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

    let base = format!("http://{http_addr}");
    let client = reqwest::Client::new();
    let origin = "compensation-begin-validation";
    let version = create_and_acquire(&client, &base, origin, "run-1").await;
    let actions = json!([{"actionId": "release", "targetChildId": "run-1/reserve"}]);

    let nats = nats_call(
        &nc,
        origin,
        "compensation.begin",
        json!({
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "recordVersion": 1,
            "actions": actions,
        }),
    )
    .await?;
    assert_eq!(nats["head"]["status"], 400, "{nats}");

    let (status, body) = post(
        &client,
        &base,
        "CompensationService",
        "Begin",
        json!({
            "origin": origin,
            "id": "run-1",
            "pid": "worker-a",
            "version": version,
            "recordVersion": 1,
            "actions": actions,
        }),
    )
    .await;
    assert_eq!(status, 400, "{body}");

    let (status, body) = post(
        &client,
        &base,
        "CompensationService",
        "Get",
        json!({"origin": origin, "id": "run-1"}),
    )
    .await;
    assert_eq!(status, 404, "{body}");

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_task).await;
    Ok(())
}
