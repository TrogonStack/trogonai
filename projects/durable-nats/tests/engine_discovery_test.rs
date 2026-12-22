//! Engine discovery over the NATS and Connect request paths.
//!
//! Requires Docker. Run with:
//!   cargo test --locked --test engine_discovery_test -- --ignored --test-threads=1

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

async fn send_nats_info(nc: &async_nats::Client, origin: &str) -> anyhow::Result<Value> {
    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    let envelope = json!({
        "kind": durable_nats::engine::ENGINE_INFO_KIND,
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin,
        },
        "data": {},
    });
    nc.publish_with_headers(
        durable_nats::stream::publish_subject(origin),
        headers,
        serde_json::to_vec(&envelope)?.into(),
    )
    .await?;
    let message = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("NATS discovery subscription closed"))?;
    Ok(serde_json::from_slice(&message.payload)?)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn engine_info_matches_over_nats_and_connect_for_one_responding_instance(
) -> anyhow::Result<()> {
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

    let nats_reply = send_nats_info(&nc, "engine-discovery").await?;
    assert_eq!(nats_reply["head"]["status"], 200, "{nats_reply}");
    let nats_info = nats_reply["data"].clone();

    let response = reqwest::Client::new()
        .post(format!(
            "http://{http_addr}/durable_nats.v1.EngineService/Info"
        ))
        .json(&json!({ "origin": "engine-discovery" }))
        .send()
        .await?;
    let status = response.status();
    let http_info: Value = response.json().await?;
    assert_eq!(status, 200, "{http_info}");

    assert_eq!(nats_info, http_info);
    assert_eq!(
        nats_info["protocolVersion"],
        durable_nats::protocol::VERSION
    );
    assert_eq!(nats_info["engineVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        nats_info["capabilities"],
        json!(durable_nats::engine::ENGINE_CAPABILITIES)
    );
    assert_eq!(nats_info["scope"], durable_nats::engine::ENGINE_INFO_SCOPE);
    assert!(nats_info["instanceId"]
        .as_str()
        .is_some_and(|id| id.starts_with("engine-")));

    let _ = shutdown_tx.send(false);
    let _ = tokio::time::timeout(Duration::from_secs(5), nats_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), http_task).await;
    Ok(())
}
