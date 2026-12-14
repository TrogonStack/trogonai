//! Interop test 1: Connect-RPC writes, NATS reads.
//!
//! Proves that a promise created via the Connect-RPC HTTP transport is
//! immediately visible through the raw NATS wire protocol.
//!
//! Requires Docker. Marked `#[ignore]` so it is skipped by default. Run with:
//!
//!   cargo test --test connect_write_nats_read -- --ignored

use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde::Serialize;
use serde_json::value::RawValue;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    runners::AsyncRunner,
    GenericImage, ImageExt,
};
use tokio::sync::watch;

// ---- Wire types (mirrors server_smoke.rs) ---- //

#[derive(Serialize)]
struct Head {
    #[serde(rename = "corrId")]
    corr_id: String,
    version: String,
    #[serde(rename = "workflow:origin")]
    origin: String,
    #[serde(rename = "workflow:debug_time")]
    debug_time: i64,
}

#[derive(Serialize)]
struct Envelope {
    kind: String,
    head: Head,
    data: Box<RawValue>,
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
async fn connect_write_nats_read() -> anyhow::Result<()> {
    // ---- 1. Start NATS container -------------------------------------------
    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::Duration {
            length: Duration::from_secs(3),
        })
        .with_cmd(["-js"])
        .start()
        .await
        .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = container
        .get_host_port_ipv4(4222)
        .await
        .map_err(|e| anyhow::anyhow!("get host port: {e}"))?;

    let nats_url = format!("nats://127.0.0.1:{host_port}");

    // ---- 2. Connect & bootstrap -------------------------------------------
    let nc = async_nats::connect(&nats_url)
        .await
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

    // ---- 5. Write via Connect-RPC -----------------------------------------
    let origin = format!("interop-{}", random_hex(4));
    let promise_id = format!("interop-1-{}", random_hex(6));
    let now = chrono::Utc::now().timestamp_millis();
    let timeout_at = now + 150_000;

    let body = serde_json::json!({
        "origin": origin,
        "id": promise_id,
        "timeoutAt": timeout_at,
        "param": { "data": "", "headers": {} },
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
        .map_err(|e| anyhow::anyhow!("Connect-RPC Create request failed: {e}"))?;

    let http_status = resp.status();
    let resp_body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| anyhow::anyhow!("decode Connect-RPC response: {e}"))?;

    assert_eq!(
        http_status.as_u16(),
        200,
        "Connect-RPC Create expected HTTP 200; body: {resp_body}"
    );

    // ---- 6. Read via raw NATS wire ----------------------------------------
    let subject = durable_nats::stream::publish_subject(&origin);
    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

    let get_data = serde_json::json!({ "id": promise_id });
    let raw_get = RawValue::from_string(serde_json::to_string(&get_data)?)?;
    let get_env = Envelope {
        kind: "promise.get".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.clone(),
            debug_time: now + 200_000,
        },
        data: raw_get,
    };

    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, serde_json::to_vec(&get_env)?.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish NATS get: {e}"))?;

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for NATS reply"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let nats_reply: serde_json::Value = serde_json::from_slice(&msg.payload)
        .map_err(|e| anyhow::anyhow!("decode NATS reply: {e}"))?;

    // ---- 7. Assert --------------------------------------------------------
    let status = nats_reply["head"]["status"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("head.status missing in NATS reply: {nats_reply}"))?;
    assert_eq!(
        status, 200,
        "NATS promise.get expected status 200, got {status}; reply: {nats_reply}"
    );

    let returned_id = nats_reply["data"]["promise"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.id missing in NATS reply: {nats_reply}"))?;
    assert_eq!(
        returned_id, promise_id,
        "NATS read promise id mismatch: got {returned_id}, want {promise_id}"
    );

    let state = nats_reply["data"]["promise"]["state"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.state missing: {nats_reply}"))?;
    assert_eq!(
        state, "pending",
        "newly created promise should be pending; got {state}"
    );
    let readback: serde_json::Value = client
        .post(format!(
            "http://{http_addr}/durable_nats.v1.PromiseService/Get"
        ))
        .json(&serde_json::json!({"origin": origin, "id": promise_id}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    for promise in [&nats_reply["data"]["promise"], &readback["promise"]] {
        assert_eq!(promise["state"], "pending");
        assert!(promise["settledAt"].is_null());
        assert!(promise["settlementSeq"].is_null());
    }

    // ---- 8. Shutdown ------------------------------------------------------
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
