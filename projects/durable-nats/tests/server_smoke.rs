//! Smoke end-to-end integration test.
//!
//! Requires Docker to be running. Marked `#[ignore]` so it is skipped by
//! default. Run with:
//!
//!   cargo test --test server_smoke -- --ignored
//!
//! The test:
//!   1. Starts a NATS 2.14.6 JetStream container via testcontainers.
//!   2. Bootstraps the WORKFLOW stream.
//!   3. Spawns the durable_nats server task.
//!   4. Sends a `promise.create` envelope over the wire using the durable-promise protocol.
//!   5. Asserts the reply has `head.status == 200` and `data.promise.id` matches.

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

// ---- Wire types (mirrors cmd/client.rs) ----------------------------------- //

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

/// Mirrors the `promise.create` data payload that the CLI builds in
/// `cmd/promises.rs` → `run_create`.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<std::collections::HashMap<String, String>>,
    data: String,
}

/// Generate a random 32-hex correlation ID matching what `new_client_corr_id`
/// produces in cmd/client.rs.
fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

// -------------------------------------------------------------------------- //

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn promise_create_returns_200() -> anyhow::Result<()> {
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

    // ---- 2. Connect ---------------------------------------------------------
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    // ---- 3. Bootstrap stream ------------------------------------------------
    durable_nats::stream::ensure_stream(&js, 1).await?;

    // ---- 4. Spawn the server ------------------------------------------------
    let (tx, rx) = watch::channel(true);
    let nc_server = nc.clone();
    let js_server = js.clone();
    let nats_url_server = nats_url.clone();

    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx,
            nc_server,
            js_server,
            nats_url_server,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,      // partitions
            vec![], // subscribe_to: empty means all
            false,  // debug mode off
        )
        .await
        {
            eprintln!("serve error: {e}");
        }
    });

    // ---- 5. Wait briefly for the consumer to be ready ----------------------
    tokio::time::sleep(Duration::from_millis(200)).await;

    // ---- 6. Build the promise.create envelope ------------------------------
    let origin = "smoke-test";
    let promise_id = format!("smoke-{}", uuid_v4_hex());

    // Far-future timeout: Unix epoch + 10 years in milliseconds.
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    let payload = PromiseCreatePayload {
        id: promise_id.clone(),
        timeout_at,
        param: Param {
            headers: None,
            data: String::new(),
        },
        tags: std::collections::HashMap::new(),
    };

    let data_json = serde_json::to_string(&payload)?;
    let raw_data = RawValue::from_string(data_json)?;

    let env = Envelope {
        kind: "promise.create".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: raw_data,
    };

    let body = serde_json::to_vec(&env)?;

    // ---- 7. Subscribe to a reply inbox before publishing ------------------
    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

    // ---- 8. Publish with Workflow-Reply-To header -------------------------
    let subject = durable_nats::stream::publish_subject(origin);
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, body.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish: {e}"))?;

    // ---- 9. Receive reply and assert ---------------------------------------
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for reply"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let reply: serde_json::Value =
        serde_json::from_slice(&msg.payload).map_err(|e| anyhow::anyhow!("decode reply: {e}"))?;

    let status = reply["head"]["status"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("head.status not an integer in reply: {reply}"))?;
    assert_eq!(
        status, 200,
        "expected status 200, got {status}; reply: {reply}"
    );

    let returned_id = reply["data"]["promise"]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("data.promise.id missing in reply: {reply}"))?;
    assert_eq!(
        returned_id, promise_id,
        "promise id mismatch: got {returned_id}, want {promise_id}"
    );

    // ---- 10. Cancel server and drop container ------------------------------
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}

/// Generates a short random hex string for unique promise IDs.
fn uuid_v4_hex() -> String {
    use rand::RngCore;
    let mut b = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}
