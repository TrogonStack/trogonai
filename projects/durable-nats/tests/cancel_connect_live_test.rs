//! Durable run cancellation over the Connect-RPC transport.
//!
//! Requires Docker. Run with:
//!   cargo test --locked --test cancel_connect_live_test -- --ignored --test-threads=1

use std::time::Duration;

use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use trogon_nats::test_support::{published_port, start_tied};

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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn cancel_service_round_trip_over_connect() -> anyhow::Result<()> {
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
    let now = chrono::Utc::now().timestamp_millis();

    let (status, created) = post(
        &client,
        &base,
        "PromiseService",
        "Create",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "timeoutAt": now + 3_600_000,
            "param": {"data": "cGFyYW0="},
            "tags": {"workflow:target": "nats://workers"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["promise"]["state"], "pending", "{created}");

    let (status, acquired) = post(
        &client,
        &base,
        "TaskService",
        "Acquire",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "version": 0,
            "pid": "worker-a",
            "ttl": 60_000
        }),
    )
    .await;
    assert_eq!(status, 200, "{acquired}");
    assert_eq!(acquired["task"]["version"], 1, "{acquired}");

    let (status, requested) = post(
        &client,
        &base,
        "CancelService",
        "Request",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "cancelId": "cancel-1",
            "reason": {"version": 1, "code": "user_request", "detail": "stop"},
            "requester": "alice"
        }),
    )
    .await;
    assert_eq!(status, 200, "{requested}");
    assert_eq!(requested["created"], true, "{requested}");
    assert_eq!(
        requested["cancellation"]["winner"], "canceled",
        "{requested}"
    );
    assert_eq!(
        requested["cancellation"]["stage"], "accepted",
        "{requested}"
    );
    assert_eq!(
        requested["cancellation"]["lease"]["pid"], "worker-a",
        "{requested}"
    );
    assert_eq!(
        requested["cancellation"]["lease"]["version"], 1,
        "{requested}"
    );
    assert!(
        requested["cancellation"]["reason"]["requesterAuthenticated"].is_null()
            || requested["cancellation"]["reason"]["requesterAuthenticated"] == false,
        "{requested}"
    );
    assert_eq!(requested["promise"]["state"], "rejected_canceled");

    let (status, retried) = post(
        &client,
        &base,
        "CancelService",
        "Request",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "cancelId": "cancel-1",
            "reason": {"version": 1, "code": "user_request", "detail": "stop"},
            "requester": "alice"
        }),
    )
    .await;
    assert_eq!(status, 200, "{retried}");
    assert!(
        retried["created"].is_null() || retried["created"] == false,
        "{retried}"
    );
    assert_eq!(
        retried["cancellation"]["acceptedAt"], requested["cancellation"]["acceptedAt"],
        "{retried}"
    );

    let (status, read) = post(
        &client,
        &base,
        "CancelService",
        "Get",
        json!({"origin": "cancel-connect", "id": "run-1"}),
    )
    .await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["cancellation"]["cancelId"], "cancel-1", "{read}");
    assert!(read.get("created").is_none(), "{read}");

    let (status, heartbeat) = post(
        &client,
        &base,
        "TaskService",
        "Heartbeat",
        json!({
            "origin": "cancel-connect",
            "pid": "worker-a",
            "tasks": [{"id": "run-1", "version": 1}]
        }),
    )
    .await;
    assert_eq!(status, 200, "{heartbeat}");
    assert_eq!(
        heartbeat["cancellations"][0]["stage"], "worker_observed",
        "{heartbeat}"
    );
    assert_eq!(
        heartbeat["cancellations"][0]["cancelId"], "cancel-1",
        "{heartbeat}"
    );

    let (status, acked) = post(
        &client,
        &base,
        "CancelService",
        "Ack",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "pid": "worker-a",
            "version": 1,
            "effect": {"certainty": "none", "evidence": "no external charge"},
            "cleanup": {"outcome": "completed"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{acked}");
    assert_eq!(acked["cancellation"]["stage"], "acknowledged", "{acked}");
    assert_eq!(
        acked["cancellation"]["worker"]["cleanup"]["outcome"], "completed",
        "{acked}"
    );
    assert_eq!(
        acked["cancellation"]["ackDigest"].as_str().map(str::len),
        Some(64),
        "{acked}"
    );
    assert!(acked.get("created").is_none(), "{acked}");

    let (status, reconciled) = post(
        &client,
        &base,
        "CancelService",
        "Reconcile",
        json!({
            "origin": "cancel-connect",
            "id": "run-1",
            "outcome": "no_effect",
            "evidence": "provider confirms no charge"
        }),
    )
    .await;
    assert_eq!(status, 200, "{reconciled}");
    assert_eq!(
        reconciled["cancellation"]["stage"], "reconciled",
        "{reconciled}"
    );
    assert_eq!(
        reconciled["cancellation"]["effect"]["certainty"], "none",
        "{reconciled}"
    );
    assert_eq!(
        reconciled["cancellation"]["reconcileDigest"]
            .as_str()
            .map(str::len),
        Some(64),
        "{reconciled}"
    );
    assert!(reconciled.get("created").is_none(), "{reconciled}");

    let (status, fenced) = post(
        &client,
        &base,
        "PromiseService",
        "Create",
        json!({
            "origin": "cancel-connect",
            "id": "run-1.0",
            "timeoutAt": now + 3_600_000,
            "param": {},
            "tags": {
                "workflow:parent": "run-1",
                "workflow:target": "nats://workers"
            }
        }),
    )
    .await;
    assert_eq!(status, 409, "{fenced}");
    assert!(
        fenced["message"]
            .as_str()
            .unwrap_or_default()
            .contains("parent_canceled"),
        "{fenced}"
    );

    let (status, missing) = post(
        &client,
        &base,
        "CancelService",
        "Request",
        json!({
            "origin": "cancel-connect",
            "id": "missing",
            "cancelId": "c",
            "reason": {"version": 1, "code": "x", "detail": ""}
        }),
    )
    .await;
    assert_eq!(status, 404, "{missing}");
    assert!(
        missing["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not_found"),
        "{missing}"
    );

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_task).await;
    Ok(())
}
