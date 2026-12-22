//! gRPC smoke test.
//!
//! Requires Docker to be running. Marked `#[ignore]` so it is skipped by
//! default. Run with:
//!
//!   cargo test --test grpc_smoke -- --ignored
//!
//! The test:
//!   1. Starts NATS 2.14.6 JetStream via testcontainers.
//!   2. Spawns `serve_connectrpc` on a random loopback port.
//!   3. Sends `PromiseService.Create` via gRPC (HTTP/2 + application/grpc+proto).
//!   4. Asserts the response promise id matches the request.

use std::time::Duration;

use connectrpc::client::{ClientConfig, Http2Connection};
use connectrpc::Protocol;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

use durable_nats::connectrpc::proto::durable_nats::v1::{
    PromiseServiceClient, PromiseServiceCreateRequest, Value,
};

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grpc_promise_create_round_trip() -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await
    .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = published_port(&container, 4222).await;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener);

    let (tx, rx) = watch::channel(true);

    let nc_http = nc.clone();
    let js_http = js.clone();
    let kv_http = kv.clone();
    let rx_http = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::connectrpc::serve_connectrpc(
            http_addr,
            nc_http,
            js_http,
            kv_http,
            rx_http,
            durable_nats::protocol::TASK_RETRY_TTL,
        )
        .await
        {
            eprintln!("Connect-RPC serve error: {e}");
        }
    });

    tokio::time::sleep(Duration::from_millis(300)).await;

    let uri: axum::http::Uri = format!("http://{http_addr}").parse()?;
    let conn = Http2Connection::connect_plaintext(uri.clone())
        .await
        .map_err(|e| anyhow::anyhow!("h2 connect: {e}"))?
        .shared(64);
    let config = ClientConfig::new(uri).with_protocol(Protocol::Grpc);
    let client = PromiseServiceClient::new(conn, config);

    let origin = format!("grpc-smoke-{}", random_hex(4));
    let promise_id = format!("p-{}", random_hex(8));
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    let req = PromiseServiceCreateRequest {
        origin: origin.clone(),
        id: promise_id.clone(),
        timeout_at,
        param: buffa::MessageField::some(Value {
            data: "hello-grpc".to_owned(),
            ..Default::default()
        }),
        tags: Default::default(),
        ..Default::default()
    };

    let resp = client
        .create(req)
        .await
        .map_err(|e| anyhow::anyhow!("gRPC Create failed: {e}"))?
        .into_owned();

    let returned_id = resp
        .promise
        .into_option()
        .ok_or_else(|| anyhow::anyhow!("promise missing in response"))?
        .id;

    assert_eq!(
        returned_id, promise_id,
        "gRPC round-trip id mismatch: got {returned_id}, want {promise_id}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
