//! Concurrent CAS contention end-to-end test.
//!
//! Sends 50 concurrent `promise.create` requests against the SAME origin
//! ("contention"), so all 50 map to the SAME KV partition and contend on
//! the KV CAS (compare-and-swap) operation inside the server.
//!
//! Verifies:
//!   - All 50 requests complete with status 200 (no lost mutations, no crashes).
//!   - All 50 promise IDs are subsequently readable via `promise.get` with state
//!     "pending" (correct idempotent state).
//!
//! The test intentionally exercises the server's CAS retry path. If the server
//! silently drops or corrupts requests under concurrent load, at least one of the
//! 50 `promise.get` calls will return 404 or a wrong state.
//!
//! Requires Docker to be running. Marked `#[ignore]` so it is skipped by
//! default. Run with:
//!
//!   cargo test --test concurrent_cas_test -- --include-ignored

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

// ── Wire types (mirrors cmd/client.rs and server_smoke.rs) ────────────────── //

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
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<HashMap<String, String>>,
    data: String,
}

#[derive(Serialize)]
struct PromiseGetPayload {
    id: String,
}

fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

/// Build a `promise.create` request envelope body for the given promise ID and origin.
fn build_create_envelope(promise_id: &str, origin: &str, timeout_at: i64) -> Vec<u8> {
    let payload = PromiseCreatePayload {
        id: promise_id.to_owned(),
        timeout_at,
        param: Param {
            headers: None,
            data: String::new(),
        },
        tags: HashMap::new(),
    };
    let data_json = serde_json::to_string(&payload).unwrap();
    let raw_data = RawValue::from_string(data_json).unwrap();

    let env = Envelope {
        kind: "promise.create".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: raw_data,
    };
    serde_json::to_vec(&env).unwrap()
}

/// Build a `promise.get` request envelope body for the given promise ID and origin.
fn build_get_envelope(promise_id: &str, origin: &str) -> Vec<u8> {
    let payload = PromiseGetPayload {
        id: promise_id.to_owned(),
    };
    let data_json = serde_json::to_string(&payload).unwrap();
    let raw_data = RawValue::from_string(data_json).unwrap();

    let env = Envelope {
        kind: "promise.get".to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: raw_data,
    };
    serde_json::to_vec(&env).unwrap()
}

// ── Test ──────────────────────────────────────────────────────────────────── //

const CONCURRENCY: usize = 50;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn concurrent_promise_create_all_succeed() -> anyhow::Result<()> {
    // ── 1. Start NATS container ───────────────────────────────────────────────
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

    // ── 2. Connect and bootstrap ──────────────────────────────────────────────
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    let js = async_nats::jetstream::new(nc.clone());

    // --partitions 1: all 50 requests land on partition 0 → single KV key for
    // the "contention" origin → maximum CAS contention.
    durable_nats::stream::ensure_stream(&js, 1).await?;

    // ── 3. Spawn the server ───────────────────────────────────────────────────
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
            vec![], // subscribe_to: all
            false,  // debug
        )
        .await
        {
            eprintln!("serve error: {e}");
        }
    });

    // Allow the server to initialise its consumers.
    tokio::time::sleep(Duration::from_millis(300)).await;

    // ── 4. Build the NATS publish subject for origin "contention" ─────────────
    let origin = "contention";
    let subject = durable_nats::stream::publish_subject(origin);
    let timeout_at = chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64;

    // ── 5. Fire 50 concurrent promise.create requests ─────────────────────────
    //
    // Each task:
    //   a. Subscribes to a unique inbox.
    //   b. Publishes the promise.create envelope with Workflow-Reply-To header.
    //   c. Waits up to 30s for the reply.
    //   d. Returns (promise_id, status_code).
    let mut tasks = Vec::with_capacity(CONCURRENCY);

    for i in 0..CONCURRENCY {
        let promise_id = format!("cas-{i}");
        let nc_i = nc.clone();
        let subject_i = subject.clone();
        let body = build_create_envelope(&promise_id, origin, timeout_at);

        tasks.push(tokio::spawn(async move {
            let inbox = nc_i.new_inbox();
            let mut sub = nc_i
                .subscribe(inbox.clone())
                .await
                .expect("subscribe inbox");

            let mut headers = HeaderMap::new();
            headers.insert("Workflow-Reply-To", inbox.as_str());

            nc_i.publish_with_headers(subject_i, headers, body.into())
                .await
                .expect("publish");

            let msg = tokio::time::timeout(Duration::from_secs(30), sub.next())
                .await
                .unwrap_or(None)
                .expect("no reply received within 30s");

            let reply: serde_json::Value =
                serde_json::from_slice(&msg.payload).expect("decode reply");

            let status = reply["head"]["status"]
                .as_i64()
                .expect("head.status not an integer");

            (promise_id, status, reply)
        }));
    }

    // ── 6. Collect results ────────────────────────────────────────────────────
    let results: Vec<(String, i64, serde_json::Value)> = futures::future::join_all(tasks)
        .await
        .into_iter()
        .map(|r| r.expect("task panicked"))
        .collect();

    // ── 7. Assert all 50 succeeded ────────────────────────────────────────────
    let mut failures: Vec<String> = Vec::new();
    for (pid, status, reply) in &results {
        if *status != 200 {
            failures.push(format!(
                "promise {pid}: expected status 200, got {status}; reply: {reply}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "Some promise.create requests failed under CAS contention:\n{}",
        failures.join("\n")
    );

    // ── 8. Verify all 50 promises exist with state "pending" ──────────────────
    //
    // Send `promise.get` for each of the 50 IDs and confirm they are readable.
    let mut get_tasks = Vec::with_capacity(CONCURRENCY);

    for i in 0..CONCURRENCY {
        let promise_id = format!("cas-{i}");
        let nc_i = nc.clone();
        let subject_i = subject.clone();
        let body = build_get_envelope(&promise_id, origin);

        get_tasks.push(tokio::spawn(async move {
            let inbox = nc_i.new_inbox();
            let mut sub = nc_i
                .subscribe(inbox.clone())
                .await
                .expect("subscribe inbox get");

            let mut headers = HeaderMap::new();
            headers.insert("Workflow-Reply-To", inbox.as_str());

            nc_i.publish_with_headers(subject_i, headers, body.into())
                .await
                .expect("publish get");

            let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
                .await
                .unwrap_or(None)
                .expect("no reply to promise.get within 10s");

            let reply: serde_json::Value =
                serde_json::from_slice(&msg.payload).expect("decode get reply");

            (promise_id, reply)
        }));
    }

    let get_results: Vec<(String, serde_json::Value)> = futures::future::join_all(get_tasks)
        .await
        .into_iter()
        .map(|r| r.expect("get task panicked"))
        .collect();

    let mut get_failures: Vec<String> = Vec::new();
    for (pid, reply) in &get_results {
        let status = reply["head"]["status"].as_i64().unwrap_or(-1);
        if status != 200 {
            get_failures.push(format!(
                "promise.get {pid}: expected 200, got {status}; reply: {reply}"
            ));
            continue;
        }
        let state = reply["data"]["promise"]["state"].as_str().unwrap_or("?");
        if state != "pending" {
            get_failures.push(format!(
                "promise {pid}: expected state 'pending', got '{state}'"
            ));
        }
    }
    assert!(
        get_failures.is_empty(),
        "Some promises are missing or have wrong state after concurrent creation:\n{}",
        get_failures.join("\n")
    );

    // ── 9. Shutdown ───────────────────────────────────────────────────────────
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    Ok(())
}
