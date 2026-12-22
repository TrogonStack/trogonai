//! Signal inbox over the Connect-RPC transport.
//!
//! Requires Docker. Run with:
//!   cargo test --locked --test signal_connect_live_test -- --ignored --test-threads=1

use std::time::Duration;

use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::{oneshot, watch};
use trogon_nats::test_support::{published_port, start_tied};

fn json_u64(value: &Value) -> u64 {
    if let Some(number) = value.as_u64() {
        return number;
    }
    value.as_str().unwrap().parse().unwrap()
}

async fn post(client: &reqwest::Client, base: &str, method: &str, body: Value) -> (u16, Value) {
    let response = client
        .post(format!("{base}/durable_nats.v1.SignalService/{method}"))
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
async fn signal_service_round_trip_over_connect() -> anyhow::Result<()> {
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

    let (status, sent) = post(
        &client,
        &base,
        "Send",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "signal": "approval",
            "messageId": "m-1",
            "payload": {"data": "aGVsbG8="}
        }),
    )
    .await;
    assert_eq!(status, 200, "{sent}");
    assert_eq!(json_u64(&sent["receipt"]["sequence"]), 1, "{sent}");
    assert_eq!(sent["receipt"]["state"], "accepted", "{sent}");
    assert!(!sent["duplicate"].as_bool().unwrap_or(false), "{sent}");

    let (status, retry) = post(
        &client,
        &base,
        "Send",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "signal": "approval",
            "messageId": "m-1",
            "payload": {"data": "aGVsbG8="}
        }),
    )
    .await;
    assert_eq!(status, 200, "{retry}");
    assert_eq!(retry["duplicate"], true, "{retry}");
    assert_eq!(json_u64(&retry["receipt"]["sequence"]), 1, "{retry}");

    let (status, received) = post(
        &client,
        &base,
        "Receive",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "signal": "approval",
            "generation": 1,
            "cursor": 0
        }),
    )
    .await;
    assert_eq!(status, 200, "{received}");
    assert_eq!(
        json_u64(&received["message"]["receipt"]["sequence"]),
        1,
        "{received}"
    );
    assert_eq!(
        received["message"]["payload"]["data"], "aGVsbG8=",
        "{received}"
    );
    assert!(!received["replay"].as_bool().unwrap_or(false), "{received}");

    let (status, read) = post(
        &client,
        &base,
        "Receipt",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "signal": "approval",
            "messageId": "m-1"
        }),
    )
    .await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["receipt"]["state"], "delivered", "{read}");
    assert_eq!(json_u64(&read["receipt"]["deliveryCount"]), 1, "{read}");

    let (status, bound) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-bind",
            "generation": 1,
            "taskId": "task-a"
        }),
    )
    .await;
    assert_eq!(status, 200, "{bound}");
    assert_eq!(bound["inbox"], "order-bind", "{bound}");
    assert_eq!(json_u64(&bound["activeGeneration"]), 1, "{bound}");
    assert_eq!(bound["taskId"], "task-a", "{bound}");

    let (status, rebound) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-bind",
            "generation": 1,
            "taskId": "task-a"
        }),
    )
    .await;
    assert_eq!(status, 200, "{rebound}");
    assert_eq!(rebound["taskId"], "task-a", "{rebound}");

    let (status, bind_conflict) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-bind",
            "generation": 1,
            "taskId": "task-b"
        }),
    )
    .await;
    assert_eq!(status, 409, "{bind_conflict}");
    assert_eq!(
        bind_conflict["details"][0]["type"],
        "durable_nats.v1.SignalErrorDetail"
    );
    assert_eq!(bind_conflict["details"][0]["debug"]["code"], "conflict");
    assert_eq!(
        json_u64(&bind_conflict["details"][0]["debug"]["activeGeneration"]),
        1
    );
    assert!(bind_conflict["details"][0]["value"].is_string());

    let (status, bind_newer) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-bind",
            "generation": 2,
            "taskId": "task-b"
        }),
    )
    .await;
    assert_eq!(status, 200, "{bind_newer}");
    assert_eq!(json_u64(&bind_newer["activeGeneration"]), 2, "{bind_newer}");

    let (status, bind_older) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-bind",
            "generation": 1,
            "taskId": "task-a"
        }),
    )
    .await;
    assert_eq!(status, 409, "{bind_older}");

    let (status, closed) = post(
        &client,
        &base,
        "Close",
        json!({"origin": "signal-connect", "inbox": "order-42"}),
    )
    .await;
    assert_eq!(status, 200, "{closed}");
    assert_eq!(closed["state"], "terminal", "{closed}");

    let (status, bind_finished) = post(
        &client,
        &base,
        "Bind",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "generation": 2,
            "taskId": "task-b"
        }),
    )
    .await;
    assert_eq!(status, 409, "{bind_finished}");

    let (status, conflict) = post(
        &client,
        &base,
        "Send",
        json!({
            "origin": "signal-connect",
            "inbox": "order-42",
            "signal": "approval",
            "messageId": "m-1",
            "payload": {"data": "ZGlmZmVyZW50"}
        }),
    )
    .await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["details"][0]["debug"]["code"], "conflict");
    assert_eq!(
        json_u64(&conflict["details"][0]["debug"]["receipt"]["sequence"]),
        1
    );
    assert!(conflict["details"][0]["value"].is_string());

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_task).await;
    Ok(())
}
