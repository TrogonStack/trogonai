//! Interop test 2: NATS writes, Connect-RPC reads.
//!
//! Proves that a promise created via the raw NATS wire protocol is immediately
//! visible through the Connect-RPC HTTP transport.
//!
//! Requires Docker. Marked `#[ignore]` so it is skipped by default. Run with:
//!
//!   cargo test --test nats_write_connect_read -- --ignored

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

// ---- Wire types (mirrors server_smoke.rs) ---- //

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
    tags: std::collections::HashMap<String, String>,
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

// -------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn nats_write_connect_read() -> anyhow::Result<()> {
    // ---- 1. Start NATS container -------------------------------------------
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::Duration {
                length: Duration::from_secs(3),
            })
            .with_cmd(["-js"])
    })
    .await
    .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = published_port(&container, 4222).await;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    // ---- 2. Connect & bootstrap -------------------------------------------
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    // ---- 3. Pick a free port for Connect-RPC HTTP -------------------------
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener);

    // ---- 4. Spawn both servers --------------------------------------------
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

    tokio::time::sleep(Duration::from_millis(300)).await;

    // ---- 5. Write via raw NATS wire ---------------------------------------
    let origin = format!("interop-{}", random_hex(4));
    let promise_id = format!("interop-2-{}", random_hex(6));
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    let payload = PromiseCreatePayload {
        id: promise_id.clone(),
        timeout_at,
        param: Param {
            data: String::new(),
        },
        tags: std::collections::HashMap::new(),
    };
    let data_json = serde_json::to_string(&payload)?;
    let raw_data = RawValue::from_string(data_json)?;

    let create_env = Envelope {
        kind: "promise.create".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.clone(),
        },
        data: raw_data,
    };

    let subject = durable_nats::stream::publish_subject(&origin);
    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, serde_json::to_vec(&create_env)?.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish NATS create: {e}"))?;

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for NATS create reply"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let nats_reply: serde_json::Value = serde_json::from_slice(&msg.payload)?;
    let nats_status = nats_reply["head"]["status"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("head.status missing: {nats_reply}"))?;
    assert_eq!(
        nats_status, 200,
        "NATS promise.create expected status 200, got {nats_status}; reply: {nats_reply}"
    );

    // ---- 6. Read via Connect-RPC ------------------------------------------
    let client = reqwest::Client::new();
    let url = format!("http://{}/durable_nats.v1.PromiseService/Get", http_addr);

    let get_body = serde_json::json!({
        "origin": origin,
        "id": promise_id,
    });

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&get_body)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Connect-RPC Get request failed: {e}"))?;

    let http_status = resp.status();
    let resp_body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("decode Connect-RPC response: {e}"))?;

    // ---- 7. Assert --------------------------------------------------------
    assert_eq!(
        http_status.as_u16(),
        200,
        "Connect-RPC Get expected HTTP 200; body: {resp_body}"
    );

    let returned_id = resp_body["promise"]["id"].as_str().ok_or_else(|| {
        anyhow::anyhow!("promise.id missing in Connect-RPC response: {resp_body}")
    })?;
    assert_eq!(
        returned_id, promise_id,
        "Connect-RPC read promise id mismatch: got {returned_id}, want {promise_id}"
    );

    // ---- 8. Shutdown ------------------------------------------------------
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
