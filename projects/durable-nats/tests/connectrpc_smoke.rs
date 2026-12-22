//! Connect-RPC smoke test.
//!
//! Requires Docker to be running. Marked `#[ignore]` so it is skipped by
//! default. Run with:
//!
//!   cargo test --test connectrpc_smoke -- --ignored
//!
//! The test:
//!   1. Starts NATS 2.14.6 JetStream via testcontainers.
//!   2. Spawns `serve_connectrpc` on a random loopback port.
//!   3. Sends `PromiseService.Create` via JSON+HTTP/1.1 (Connect-RPC unary).
//!   4. Asserts HTTP 200 and that `promise.id` matches.
//!   5. Round-trip: verifies the same promise is readable via the NATS path.

use std::collections::HashMap;
use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde::Serialize;
use serde_json::value::RawValue;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

// ---- Wire types for the NATS path (same as server_smoke.rs) ---- //

#[derive(Serialize)]
struct Head {
    #[serde(rename = "corrId")]
    corr_id: String,
    version: String,
    #[serde(rename = "workflow:origin")]
    origin: String,
}

#[derive(Serialize)]
struct Envelope {
    kind: String,
    head: Head,
    data: Box<RawValue>,
}

#[derive(Serialize)]
struct PromiseCreatePayload {
    id: String,
    #[serde(rename = "timeoutAt")]
    timeout_at: i64,
    param: Param,
    tags: HashMap<String, String>,
}

#[derive(Serialize)]
struct Param {
    data: String,
}

fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

// ---- Tests ---- //

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn connect_rpc_promise_create_returns_200() -> anyhow::Result<()> {
    // ---- 1. Start NATS container -------------------------------------------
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

    // ---- 2. Connect & bootstrap ----------------------------------------
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    // ---- 3. Pick a free port for Connect-RPC HTTP ----------------------
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener); // release it; serve_connectrpc will rebind

    // ---- 4. Spawn NATS server + Connect-RPC HTTP server ----------------
    let (tx, rx) = watch::channel(true);

    let nc_nats = nc.clone();
    let js_nats = js.clone();
    let nats_url_server = nats_url.clone();
    let rx_nats = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx_nats,
            nc_nats,
            js_nats,
            nats_url_server,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
        )
        .await
        {
            eprintln!("NATS serve error: {e}");
        }
    });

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

    // ---- 5. Wait for servers to be ready --------------------------------
    tokio::time::sleep(Duration::from_millis(300)).await;

    // ---- 6. Send PromiseService.Create via Connect-RPC JSON/HTTP --------
    let origin = format!("connect-smoke-{}", random_hex(4));
    let promise_id = format!("p-{}", random_hex(8));
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    let body = serde_json::json!({
        "origin": origin,
        "id": promise_id,
        "timeoutAt": timeout_at,
        "param": { "data": "hello-connect-rpc", "headers": {} },
        "tags": {},
    });

    let client = reqwest::Client::new();
    let url = format!("http://{}/durable_nats.v1.PromiseService/Create", http_addr);

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("HTTP request failed: {e}"))?;

    let http_status = resp.status();
    let resp_body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("decode response body: {e}"))?;

    assert_eq!(
        http_status.as_u16(),
        200,
        "expected HTTP 200 from Connect-RPC; body: {resp_body}"
    );

    let returned_id = resp_body["promise"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("promise.id missing in response: {resp_body}"))?;
    assert_eq!(
        returned_id, promise_id,
        "promise id mismatch: got {returned_id}, want {promise_id}"
    );

    // ---- 7. Round-trip: read the same promise via NATS path -------------
    let subject = durable_nats::stream::publish_subject(&origin);
    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

    let get_payload = PromiseCreatePayload {
        id: promise_id.clone(),
        timeout_at,
        param: Param {
            data: String::new(),
        },
        tags: HashMap::new(),
    };
    let get_data = serde_json::to_string(&serde_json::json!({ "id": promise_id }))?;
    let raw_get = RawValue::from_string(get_data)?;
    let get_env = Envelope {
        kind: "promise.get".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.clone(),
        },
        data: raw_get,
    };
    let _ = get_payload; // suppress unused warning

    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, serde_json::to_vec(&get_env)?.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish get: {e}"))?;

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for NATS reply"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let nats_reply: serde_json::Value = serde_json::from_slice(&msg.payload)?;

    let nats_status = nats_reply["head"]["status"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("head.status missing in NATS reply: {nats_reply}"))?;
    assert_eq!(
        nats_status, 200,
        "NATS promise.get expected status 200, got {nats_status}; reply: {nats_reply}"
    );

    let nats_id = nats_reply["data"]["promise"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.id missing in NATS reply: {nats_reply}"))?;
    assert_eq!(
        nats_id, promise_id,
        "NATS round-trip id mismatch: got {nats_id}, want {promise_id}"
    );

    // ---- 8. Shutdown ---------------------------------------------------
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
