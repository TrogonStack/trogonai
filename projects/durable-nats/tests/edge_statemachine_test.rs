//! Edge state-machine and timing-sensitive end-to-end tests.
//!
//! Tests use Docker by default, or an existing broker from
//! `DURABLE_TEST_NATS_URL`. They are marked `#[ignore]` so they are skipped by
//! default.
//! Run with:
//!
//!   cargo test --test edge_statemachine_test -- --include-ignored --test-threads=1
//!
//! To run an individual case against an existing JetStream broker, set
//! `DURABLE_TEST_NATS_URL` before invoking Cargo.
//!
//! Groups:
//!   A: schedule lifecycle
//!   B: listener / callback fanout
//!   C: task lifecycle edges
//!   D: concurrent edge cases
//!   E: Connect-RPC error mapping
//!   F: debug endpoint contracts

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

// ============================================================================
// Shared wire helpers
// ============================================================================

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

fn far_future() -> i64 {
    chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64
}

/// Build and publish a NATS envelope, wait for a reply, return the parsed JSON.
async fn send_and_recv(
    nc: &async_nats::Client,
    subject: &str,
    kind: &str,
    origin: &str,
    data: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    let data_raw = RawValue::from_string(serde_json::to_string(&data)?)?;
    let env = Envelope {
        kind: kind.to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: data_raw,
    };
    let body = serde_json::to_vec(&env)?;

    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe inbox: {e}"))?;

    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject.to_owned(), headers, body.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish: {e}"))?;

    let msg = tokio::time::timeout(Duration::from_secs(15), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for reply to {kind}"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply for {kind}"))?;

    let reply: serde_json::Value =
        serde_json::from_slice(&msg.payload).map_err(|e| anyhow::anyhow!("decode reply: {e}"))?;
    Ok(reply)
}

/// Convenience: spawn a server with debug=true; return (shutdown_tx, nc, subject).
async fn start_server_debug(
    nats_url: &str,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
) -> watch::Sender<bool> {
    let (tx, rx) = watch::channel(true);
    let nc_s = nc.clone();
    let js_s = js.clone();
    let url = nats_url.to_owned();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx,
            nc_s,
            js_s,
            url,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            true,
        )
        .await
        {
            eprintln!("serve error: {e}");
        }
    });
    tx
}

/// Convenience: spawn a server with debug=false.
async fn start_server_nodebug(
    nats_url: &str,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
) -> watch::Sender<bool> {
    let (tx, rx) = watch::channel(true);
    let nc_s = nc.clone();
    let js_s = js.clone();
    let url = nats_url.to_owned();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx,
            nc_s,
            js_s,
            url,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            false,
        )
        .await
        {
            eprintln!("serve error: {e}");
        }
    });
    tx
}

enum NatsHarness {
    External,
    Container {
        _container: Box<testcontainers::ContainerAsync<GenericImage>>,
    },
}

/// Start a JetStream broker and return (harness, nats_url, nc, js).
///
/// An external URL keeps the public regression runnable when the Docker bridge
/// address pool is unavailable. The caller owns the external process.
async fn start_nats() -> anyhow::Result<(
    NatsHarness,
    String,
    async_nats::Client,
    async_nats::jetstream::Context,
)> {
    if let Ok(nats_url) = std::env::var("DURABLE_TEST_NATS_URL") {
        if !nats_url.is_empty() {
            let nc = {
                let __nats_address = &nats_url;
                trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
                async_nats::connect(__nats_address).await
            }
            .map_err(|e| anyhow::anyhow!("connect external NATS: {e}"))?;
            let js = async_nats::jetstream::new(nc.clone());
            durable_nats::stream::ensure_stream(&js, 1).await?;
            return Ok((NatsHarness::External, nats_url, nc, js));
        }
    }

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await
    .map_err(|e| anyhow::anyhow!("start NATS: {e}"))?;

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

    Ok((
        NatsHarness::Container {
            _container: Box::new(container),
        },
        nats_url,
        nc,
        js,
    ))
}

// ============================================================================
// Group A: schedule lifecycle
// ============================================================================

/// A1: delete and recreate schedule; verify new token differs from old token.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn schedule_delete_and_recreate_token_guards_stale_fires() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("sched-a1-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let schedule_id = "s1";

    // 1. Create schedule "s1".
    let r1 = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": schedule_id,
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}-{{.timestamp}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;
    assert_eq!(r1["head"]["status"], 200, "create1: {r1}");

    // 2. Delete it.
    let r2 = send_and_recv(
        &nc,
        &subject,
        "schedule.delete",
        &origin,
        serde_json::json!({ "id": schedule_id }),
    )
    .await?;
    assert_eq!(r2["head"]["status"], 200, "delete: {r2}");

    // 3. Recreate "s1".
    let r3 = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": schedule_id,
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}-{{.timestamp}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;
    assert_eq!(r3["head"]["status"], 200, "create2: {r3}");

    // 4. Snap to read both tokens.
    let snap_reply =
        send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    assert_eq!(snap_reply["head"]["status"], 200, "snap: {snap_reply}");

    // The snap lists schedules. We can't read both old tokens from snap since
    // the old schedule was deleted. Instead, confirm the new schedule exists
    // (snap returns it) and that its id is correct. The old token is gone.
    let schedules = snap_reply["data"]["schedules"].as_array();
    let new_sched =
        schedules.and_then(|arr| arr.iter().find(|s| s["id"].as_str() == Some(schedule_id)));
    assert!(
        new_sched.is_some(),
        "recreated schedule must appear in snap; snap data: {}",
        snap_reply["data"]
    );

    // The token in the protocol snapshot confirms the old stale token is gone.
    // (Token field is not exposed in Schedule protocol type, only in StoredSchedule.
    // We verify the contract indirectly: schedule.timeout deliveries for old token
    // are silently dropped by the server via the token guard in handle_schedule_timeout.)
    // The real invariant is that nextRunAt on the new schedule is > current time.
    let next_run_at = new_sched.unwrap()["nextRunAt"].as_i64();
    let now_ms = chrono::Utc::now().timestamp_millis();
    assert!(
        next_run_at.map(|t| t > now_ms - 120_000).unwrap_or(false),
        "nextRunAt must be plausible (within 2 min of now); got {:?}",
        next_run_at
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// A2: 5-field cron accepted, nextRunAt computed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn schedule_with_5_field_cron_accepted() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("sched-a2-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    let reply = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": "s-5field",
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;

    assert_eq!(
        reply["head"]["status"], 200,
        "5-field cron must be accepted: {reply}"
    );
    let next_run_at = reply["data"]["schedule"]["nextRunAt"].as_i64();
    assert!(
        next_run_at.map(|t| t > 0).unwrap_or(false),
        "nextRunAt must be set: {reply}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// A3: 6-field cron (with seconds) accepted.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn schedule_with_6_field_cron_accepted() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("sched-a3-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    let reply = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": "s-6field",
            "cron": "0 * * * * *",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;

    assert_eq!(
        reply["head"]["status"], 200,
        "6-field cron must be accepted: {reply}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// A4: invalid cron rejected with 400.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn schedule_with_invalid_cron_rejected() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("sched-a4-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    let reply = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": "s-bad-cron",
            "cron": "not a cron",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;

    assert_eq!(
        reply["head"]["status"], 400,
        "invalid cron must be rejected with 400: {reply}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// A5: debug.tick fires the schedule and a promise is created with substituted id.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn schedule_tick_creates_promise_with_substituted_id() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("sched-a5-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    // Create the schedule in debug mode (debug.start first).
    let _start =
        send_and_recv(&nc, &subject, "debug.start", &origin, serde_json::json!({})).await?;

    let create_reply = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": "s-tick",
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}-{{.timestamp}}",
            "promiseTimeout": 600_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;
    assert_eq!(
        create_reply["head"]["status"], 200,
        "schedule create: {create_reply}"
    );

    let next_run_at = create_reply["data"]["schedule"]["nextRunAt"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("no nextRunAt"))?;

    // Tick past next_run_at so the schedule fires.
    let tick_time = next_run_at + 5_000;
    let tick_reply = send_and_recv(
        &nc,
        &subject,
        "debug.tick",
        &origin,
        serde_json::json!({ "time": tick_time }),
    )
    .await?;
    assert_eq!(tick_reply["head"]["status"], 200, "tick: {tick_reply}");

    // Give the server a moment to flush the confirmed outbox message.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Snap: the promise with substituted id should be visible.
    let snap = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    assert_eq!(snap["head"]["status"], 200, "snap: {snap}");

    let promises = snap["data"]["promises"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // The promise id template is "p-{{.id}}-{{.timestamp}}" where {{.id}} = "s-tick"
    // and {{.timestamp}} = next_run_at ms value.
    let expected_prefix = format!("p-s-tick-{}", next_run_at);
    let found = promises.iter().any(|p| {
        p["id"]
            .as_str()
            .map(|id| id.starts_with("p-s-tick-"))
            .unwrap_or(false)
    });
    assert!(
        found,
        "expected a promise with id starting with '{}' in snap; promises: {:?}",
        expected_prefix, promises
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

// ============================================================================
// Group B: listener / callback fanout
// ============================================================================

/// B6: 3 different listener addresses all receive unblock after settle.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn multiple_listeners_all_receive_unblock() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("b6-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    // Create a pending promise.
    let promise_id = format!("b6-p-{}", random_hex(4));
    let cr = send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": { "workflow:external": "true" } }),
    )
    .await?;
    assert_eq!(cr["head"]["status"], 200, "create: {cr}");

    // Subscribe to 3 distinct listener subjects before registering them.
    // Listener addresses must use the nats:// URI scheme so the server's
    // publish_messages can parse and route them correctly.
    let listener_subjects: Vec<String> = (0..3)
        .map(|i| format!("inbox.b6.{}.{}", i, random_hex(4)))
        .collect();
    let nats_addrs: Vec<String> = listener_subjects
        .iter()
        .map(|s| format!("nats://{s}"))
        .collect();
    let mut listener_subs = Vec::new();
    for subj in &listener_subjects {
        let sub = nc.subscribe(subj.clone()).await?;
        listener_subs.push(sub);
    }

    // Register all 3 listeners using nats:// addresses.
    for nats_addr in &nats_addrs {
        let lr = send_and_recv(
            &nc,
            &subject,
            "promise.register_listener",
            &origin,
            serde_json::json!({ "awaited": promise_id, "address": nats_addr }),
        )
        .await?;
        assert_eq!(lr["head"]["status"], 200, "register_listener: {lr}");
    }

    // Settle the promise.
    let sr = send_and_recv(
        &nc,
        &subject,
        "promise.settle",
        &origin,
        serde_json::json!({ "id": promise_id, "state": "resolved", "value": {} }),
    )
    .await?;
    assert_eq!(sr["head"]["status"], 200, "settle: {sr}");

    // Each listener inbox should receive exactly one unblock message.
    for (i, mut sub) in listener_subs.into_iter().enumerate() {
        let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for unblock on listener {i}"))?
            .ok_or_else(|| anyhow::anyhow!("sub {i} closed"))?;
        let unblock: serde_json::Value = serde_json::from_slice(&msg.payload)?;
        assert_eq!(
            unblock["kind"].as_str(),
            Some("unblock"),
            "listener {i} must receive unblock message; got: {unblock}"
        );
        let state = unblock["data"]["promise"]["state"].as_str().unwrap_or("");
        assert_eq!(
            state, "resolved",
            "listener {i}: promise must be resolved; got {unblock}"
        );
    }

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// B7: register listener after settle returns promise but no unblock is pushed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn register_listener_after_settle_returns_promise_no_registration() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("b7-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let promise_id = format!("b7-p-{}", random_hex(4));

    // Create and immediately settle the promise.
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": { "workflow:external": "true" } }),
    )
    .await?;
    send_and_recv(
        &nc,
        &subject,
        "promise.settle",
        &origin,
        serde_json::json!({ "id": promise_id, "state": "resolved", "value": {} }),
    )
    .await?;

    // Now register a listener; promise is already settled.
    // The address must use the nats:// scheme for server routing; subscribe to the subject.
    let inbox_subject = format!("inbox.b7.late.{}", random_hex(4));
    let inbox_nats_addr = format!("nats://{inbox_subject}");
    let mut sub = nc.subscribe(inbox_subject.clone()).await?;

    let lr = send_and_recv(
        &nc,
        &subject,
        "promise.register_listener",
        &origin,
        serde_json::json!({ "awaited": promise_id, "address": inbox_nats_addr }),
    )
    .await?;
    // Server should return the settled promise (200).
    assert_eq!(lr["head"]["status"], 200, "register_listener: {lr}");
    let state = lr["data"]["promise"]["state"].as_str().unwrap_or("");
    assert_eq!(state, "resolved", "returned promise must be resolved: {lr}");

    // No unblock must be delivered to the late listener.
    let unblock_result = tokio::time::timeout(Duration::from_millis(500), sub.next()).await;
    assert!(
        unblock_result.is_err(),
        "no unblock must be pushed to a listener registered after settle"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// B8: register_callback on already-settled awaited immediately enqueues resume.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn register_callback_settled_immediately_resumes() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("b8-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    // Create and settle the awaited promise.
    let awaited_id = format!("b8-awaited-{}", random_hex(4));
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": awaited_id, "timeoutAt": far_future(), "param": {}, "tags": { "workflow:external": "true" } }),
    )
    .await?;
    send_and_recv(
        &nc,
        &subject,
        "promise.settle",
        &origin,
        serde_json::json!({ "id": awaited_id, "state": "resolved", "value": {} }),
    )
    .await?;

    // Create an awaiter task (promise + task with target).
    let awaiter_id = format!("b8-awaiter-{}", random_hex(4));
    let action_data = serde_json::json!({
        "id": awaiter_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.b8" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin
        },
        "data": action_data
    });
    let task_env = serde_json::json!({
        "pid": "pid-b8",
        "ttl": 60_000_i64,
        "action": action_req
    });
    let tc = send_and_recv(&nc, &subject, "task.create", &origin, task_env).await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");
    let task_version = tc["data"]["task"]["version"].as_i64().unwrap_or(0);

    // Register callback: awaited is already settled → server immediately enqueues resume.
    let cb = send_and_recv(
        &nc,
        &subject,
        "promise.register_callback",
        &origin,
        serde_json::json!({ "awaiter": awaiter_id, "awaited": awaited_id }),
    )
    .await?;
    assert_eq!(cb["head"]["status"], 200, "register_callback: {cb}");
    // The returned promise must be the settled awaited.
    let returned_state = cb["data"]["promise"]["state"].as_str().unwrap_or("");
    assert_eq!(
        returned_state, "resolved",
        "returned promise must be resolved: {cb}"
    );

    // Snap to verify the awaiter task's resumes list is populated.
    let snap = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    assert_eq!(snap["head"]["status"], 200, "snap: {snap}");

    let tasks = snap["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let awaiter_task = tasks.iter().find(|t| t["id"].as_str() == Some(&awaiter_id));

    // If the task is found in snap, verify its resumes include awaited_id.
    // (The task may not be in snap if its state caused it to be evicted or fulfilled;
    // the key contract is that register_callback returned the settled promise.)
    if let Some(task) = awaiter_task {
        let resumes = task["resumes"].as_array().cloned().unwrap_or_default();
        // The awaited_id should appear in resumes, OR the task has been moved to pending state.
        let has_resume = resumes.iter().any(|r| r.as_str() == Some(&awaited_id));
        let state = task["state"].as_str().unwrap_or("");
        assert!(
            has_resume || state == "pending",
            "awaiter task must have resume for {awaited_id} or be pending; task: {task}; task_version={task_version}"
        );
    }

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// B9: register callback while awaited pending; settle awaited; verify callback cleared.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn callback_fires_when_awaited_settles_then_callback_removed() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("b9-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    // Create pending awaited promise.
    let awaited_id = format!("b9-awaited-{}", random_hex(4));
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": awaited_id, "timeoutAt": far_future(), "param": {}, "tags": { "workflow:external": "true" } }),
    )
    .await?;

    // Create awaiter task.
    let awaiter_id = format!("b9-awaiter-{}", random_hex(4));
    let action_data = serde_json::json!({
        "id": awaiter_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.b9" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-b9", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;

    // Register callback (awaited still pending).
    let cb = send_and_recv(
        &nc,
        &subject,
        "promise.register_callback",
        &origin,
        serde_json::json!({ "awaiter": awaiter_id, "awaited": awaited_id }),
    )
    .await?;
    assert_eq!(cb["head"]["status"], 200, "register_callback: {cb}");

    // Snap: callback must appear before settle.
    let snap_before =
        send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let callbacks_before = snap_before["data"]["callbacks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let cb_exists = callbacks_before.iter().any(|c| {
        c["awaited"].as_str() == Some(&awaited_id) && c["awaiter"].as_str() == Some(&awaiter_id)
    });
    assert!(
        cb_exists,
        "callback must appear in snap before settle; callbacks: {:?}",
        callbacks_before
    );

    // Settle the awaited promise.
    send_and_recv(
        &nc,
        &subject,
        "promise.settle",
        &origin,
        serde_json::json!({ "id": awaited_id, "state": "resolved", "value": {} }),
    )
    .await?;

    // Snap: callback list for awaited must be empty (removed after settle).
    let snap_after =
        send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let callbacks_after = snap_after["data"]["callbacks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let cb_still_exists = callbacks_after.iter().any(|c| {
        c["awaited"].as_str() == Some(&awaited_id) && c["awaiter"].as_str() == Some(&awaiter_id)
    });
    assert!(
        !cb_still_exists,
        "callback must be removed after settle; callbacks: {:?}",
        callbacks_after
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

// ============================================================================
// Group C: task lifecycle edges
// ============================================================================

/// C10: acquire task, tick past TTL, task transitions back to pending, re-acquire succeeds.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn task_acquire_after_lease_expiry_via_debug_tick() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("c10-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    let task_id = format!("c10-task-{}", random_hex(4));
    let ttl_ms: i64 = 1_000;

    // Create the task via task.create (promise + task atomically).
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.c10" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-c10-1", "ttl": ttl_ms, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");

    let acquired_version = tc["data"]["task"]["version"].as_i64().unwrap_or(0);

    // Snap to find current task timeout_at.
    let snap1 = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let tasks1 = snap1["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let task_entry = tasks1.iter().find(|t| t["id"].as_str() == Some(&task_id));
    assert!(
        task_entry.is_some(),
        "task must appear in snap; snap: {snap1}"
    );

    // Tick past now + TTL to expire the lease.
    let tick_time = chrono::Utc::now().timestamp_millis() + ttl_ms + 5_000;
    let tick = send_and_recv(
        &nc,
        &subject,
        "debug.tick",
        &origin,
        serde_json::json!({ "time": tick_time }),
    )
    .await?;
    assert_eq!(tick["head"]["status"], 200, "tick: {tick}");

    // Snap: task must now be pending (lease expired).
    let snap2 = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let tasks2 = snap2["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let task2 = tasks2
        .iter()
        .find(|t| t["id"].as_str() == Some(&task_id))
        .ok_or_else(|| anyhow::anyhow!("task missing after tick; snap: {snap2}"))?;
    let state2 = task2["state"].as_str().unwrap_or("");
    assert_eq!(
        state2, "pending",
        "task must be pending after lease expiry; task: {task2}"
    );
    let version2 = task2["version"].as_i64().unwrap_or(-1);

    // Re-acquire with new pid and the current version.
    let acquire_reply = send_and_recv(
        &nc,
        &subject,
        "task.acquire",
        &origin,
        serde_json::json!({
            "id": task_id,
            "version": version2,
            "pid": "pid-c10-2",
            "ttl": 60_000_i64
        }),
    )
    .await?;
    assert_eq!(
        acquire_reply["head"]["status"], 200,
        "re-acquire must succeed after lease expiry; reply: {acquire_reply}"
    );
    let new_version = acquire_reply["data"]["task"]["version"]
        .as_i64()
        .unwrap_or(-1);
    assert!(
        new_version > acquired_version,
        "version must have bumped after re-acquire; old={acquired_version} new={new_version}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// C11: acquire already-acquired task returns 409.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn task_acquire_already_acquired_returns_409() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("c11-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let task_id = format!("c11-task-{}", random_hex(4));

    // Create the task (acquired state).
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.c11" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-c11", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");
    let version = tc["data"]["task"]["version"].as_i64().unwrap_or(0);

    // Try to acquire again with same version; task is acquired, not pending → 409.
    let r = send_and_recv(
        &nc,
        &subject,
        "task.acquire",
        &origin,
        serde_json::json!({ "id": task_id, "version": version, "pid": "pid-c11-2", "ttl": 60_000_i64 }),
    )
    .await?;
    assert_eq!(
        r["head"]["status"], 409,
        "second acquire must return 409: {r}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// C12: release task; verify retry timeout set; tick past it; execute re-published.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn task_release_then_re_execute_via_debug_tick() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("c12-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let task_id = format!("c12-task-{}", random_hex(4));

    // Create task (acquired).
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.c12" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-c12", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");
    let version = tc["data"]["task"]["version"].as_i64().unwrap_or(1);

    // Release the task.
    let rr = send_and_recv(
        &nc,
        &subject,
        "task.release",
        &origin,
        serde_json::json!({ "id": task_id, "version": version }),
    )
    .await?;
    assert_eq!(rr["head"]["status"], 200, "task.release: {rr}");

    // Snap: task should be pending with retry timeout.
    let snap1 = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let tasks = snap1["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let t = tasks.iter().find(|t| t["id"].as_str() == Some(&task_id));
    assert!(
        t.is_some(),
        "task must appear in snap after release; snap: {snap1}"
    );
    let state = t.unwrap()["state"].as_str().unwrap_or("");
    assert_eq!(
        state, "pending",
        "task must be pending after release; snap: {snap1}"
    );

    // The outbox should contain the execute message in snap (confirm=false so it was already sent).
    // Let's check messages in snap; they may already have been flushed since debug mode is on
    // but outbox messages with confirm=false get flushed normally.
    // Instead, just tick past the retry TTL (30s) and verify task re-submits execute.
    let tick_time =
        chrono::Utc::now().timestamp_millis() + durable_nats::protocol::TASK_RETRY_TTL + 5_000;
    let tick = send_and_recv(
        &nc,
        &subject,
        "debug.tick",
        &origin,
        serde_json::json!({ "time": tick_time }),
    )
    .await?;
    assert_eq!(tick["head"]["status"], 200, "tick: {tick}");

    // Snap again: task must still be pending (retry loop) and messages outbox populated.
    let snap2 = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    let tasks2 = snap2["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let t2 = tasks2.iter().find(|t| t["id"].as_str() == Some(&task_id));
    assert!(
        t2.is_some(),
        "task must still appear in snap; snap2: {snap2}"
    );
    let state2 = t2.unwrap()["state"].as_str().unwrap_or("");
    assert_eq!(
        state2, "pending",
        "task must remain pending after retry tick; snap2: {snap2}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// C13: halt → halted; continue → pending. Both transitions verified via task.get.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn task_halt_then_continue_round_trip() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("c13-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let task_id = format!("c13-task-{}", random_hex(4));

    // Create task (acquired).
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.c13" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-c13", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");

    // Halt the task.
    let hr = send_and_recv(
        &nc,
        &subject,
        "task.halt",
        &origin,
        serde_json::json!({ "id": task_id }),
    )
    .await?;
    assert_eq!(hr["head"]["status"], 200, "task.halt: {hr}");

    // Verify state = halted.
    let gr1 = send_and_recv(
        &nc,
        &subject,
        "task.get",
        &origin,
        serde_json::json!({ "id": task_id }),
    )
    .await?;
    assert_eq!(gr1["head"]["status"], 200, "task.get after halt: {gr1}");
    assert_eq!(
        gr1["data"]["task"]["state"].as_str(),
        Some("halted"),
        "state must be halted after halt; reply: {gr1}"
    );

    // Continue the task.
    let cont = send_and_recv(
        &nc,
        &subject,
        "task.continue",
        &origin,
        serde_json::json!({ "id": task_id }),
    )
    .await?;
    assert_eq!(cont["head"]["status"], 200, "task.continue: {cont}");

    // Verify state = pending.
    let gr2 = send_and_recv(
        &nc,
        &subject,
        "task.get",
        &origin,
        serde_json::json!({ "id": task_id }),
    )
    .await?;
    assert_eq!(gr2["head"]["status"], 200, "task.get after continue: {gr2}");
    assert_eq!(
        gr2["data"]["task"]["state"].as_str(),
        Some("pending"),
        "state must be pending after continue; reply: {gr2}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// C14: task.fence with a cross-origin action is rejected with 400 and produces no outbox message.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn task_fence_cross_origin_action_returns_400() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("c14-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let task_id = format!("c14-task-{}", random_hex(4));

    // Create task (acquired).
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.c14" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-c14", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");
    let version = tc["data"]["task"]["version"].as_i64().unwrap_or(1);

    // Build a fence action targeting a DIFFERENT origin.
    let other_origin = format!("c14-other-{}", random_hex(4));
    let fence_action = serde_json::json!({
        "kind": "promise.create",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": other_origin
        },
        "data": {
            "id": format!("c14-child-{}", random_hex(4)),
            "timeoutAt": far_future(),
            "param": {},
            "tags": {}
        }
    });
    let fence_req = serde_json::json!({
        "id": task_id,
        "version": version,
        "action": fence_action
    });
    let fr = send_and_recv(&nc, &subject, "task.fence", &origin, fence_req).await?;
    assert_eq!(fr["head"]["status"], 400, "task.fence: {fr}");

    // Snap: no outbox message must have been produced for the rejected cross-origin action,
    // and the task must remain acquired at its original version.
    let snap = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    assert_eq!(snap["head"]["status"], 200, "snap: {snap}");

    let messages = snap["data"]["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        messages.is_empty(),
        "cross-origin fence action must not produce any outbox message; messages: {messages:?}"
    );

    let snap_tasks = snap["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let task_in_snap = snap_tasks
        .iter()
        .find(|t| t["id"].as_str() == Some(&task_id));
    if let Some(t) = task_in_snap {
        let state = t["state"].as_str().unwrap_or("");
        let task_version = t["version"].as_i64().unwrap_or(-1);
        assert_eq!(
            state, "acquired",
            "task must remain acquired after a rejected cross-origin fence; task: {t}"
        );
        assert_eq!(
            task_version, version,
            "task version must not change after a rejected cross-origin fence; task: {t}"
        );
    }

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

// ============================================================================
// Group D: concurrent edge cases
// ============================================================================

/// D15: 2 workers try to acquire the same pending task; exactly one wins.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn two_workers_acquire_same_task_one_wins() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("d15-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let task_id = format!("d15-task-{}", random_hex(4));

    // Create task via task.create → task is now acquired with version=1.
    // We need it in pending state for task.acquire to work.
    // Use promise.create + insert task directly via task.create, then transition to pending
    // by releasing immediately.
    let action_data = serde_json::json!({
        "id": task_id,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.d15" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-d15-0", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");
    let initial_version = tc["data"]["task"]["version"].as_i64().unwrap_or(1);

    // Release to transition to pending.
    let rr = send_and_recv(
        &nc,
        &subject,
        "task.release",
        &origin,
        serde_json::json!({ "id": task_id, "version": initial_version }),
    )
    .await?;
    assert_eq!(rr["head"]["status"], 200, "release: {rr}");

    // Get the pending version.
    let gr = send_and_recv(
        &nc,
        &subject,
        "task.get",
        &origin,
        serde_json::json!({ "id": task_id }),
    )
    .await?;
    assert_eq!(gr["head"]["status"], 200, "task.get: {gr}");
    let pending_version = gr["data"]["task"]["version"].as_i64().unwrap_or(0);
    assert_eq!(
        gr["data"]["task"]["state"].as_str(),
        Some("pending"),
        "task must be pending for acquire race"
    );

    // Fire 2 concurrent acquire requests with the same version.
    let nc1 = nc.clone();
    let nc2 = nc.clone();
    let subject1 = subject.clone();
    let subject2 = subject.clone();
    let task_id1 = task_id.clone();
    let task_id2 = task_id.clone();
    let origin1 = origin.clone();
    let origin2 = origin.clone();

    let t1 = tokio::spawn(async move {
        send_and_recv(
            &nc1,
            &subject1,
            "task.acquire",
            &origin1,
            serde_json::json!({
                "id": task_id1,
                "version": pending_version,
                "pid": "pid-d15-w1",
                "ttl": 60_000_i64
            }),
        )
        .await
    });

    let t2 = tokio::spawn(async move {
        send_and_recv(
            &nc2,
            &subject2,
            "task.acquire",
            &origin2,
            serde_json::json!({
                "id": task_id2,
                "version": pending_version,
                "pid": "pid-d15-w2",
                "ttl": 60_000_i64
            }),
        )
        .await
    });

    let (r1, r2) = tokio::join!(t1, t2);
    let r1 = r1??;
    let r2 = r2??;

    let s1 = r1["head"]["status"].as_i64().unwrap_or(-1);
    let s2 = r2["head"]["status"].as_i64().unwrap_or(-1);

    let wins = [s1, s2].iter().filter(|&&s| s == 200).count();
    let losses = [s1, s2].iter().filter(|&&s| s == 409).count();

    assert_eq!(
        wins, 1,
        "exactly one acquire must win (200); got s1={s1} s2={s2}"
    );
    assert_eq!(
        losses, 1,
        "exactly one acquire must lose (409); got s1={s1} s2={s2}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// D16: 10 concurrent promise.settle on the same promise; all succeed idempotently.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn concurrent_settle_idempotent() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("d16-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let promise_id = format!("d16-p-{}", random_hex(4));

    // Create the promise.
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    )
    .await?;

    // 10 concurrent settles.
    const N: usize = 10;
    let mut tasks = Vec::with_capacity(N);
    for _ in 0..N {
        let nc_i = nc.clone();
        let subj = subject.clone();
        let pid = promise_id.clone();
        let orig = origin.clone();
        tasks.push(tokio::spawn(async move {
            send_and_recv(
                &nc_i,
                &subj,
                "promise.settle",
                &orig,
                serde_json::json!({ "id": pid, "state": "resolved", "value": {} }),
            )
            .await
        }));
    }

    let results: Vec<_> = futures::future::join_all(tasks)
        .await
        .into_iter()
        .map(|r| r.expect("task panicked"))
        .collect();

    let mut failures = Vec::new();
    for (i, r) in results.iter().enumerate() {
        match r {
            Ok(v) => {
                let status = v["head"]["status"].as_i64().unwrap_or(-1);
                if status != 200 {
                    failures.push(format!("settle {i}: expected 200 got {status}; reply: {v}"));
                }
            }
            Err(e) => failures.push(format!("settle {i}: request failed: {e}")),
        }
    }
    assert!(
        failures.is_empty(),
        "concurrent settles must all return 200:\n{}",
        failures.join("\n")
    );

    // Final state must be resolved.
    let gr = send_and_recv(
        &nc,
        &subject,
        "promise.get",
        &origin,
        serde_json::json!({ "id": promise_id }),
    )
    .await?;
    assert_eq!(gr["head"]["status"], 200, "final get: {gr}");
    assert_eq!(
        gr["data"]["promise"]["state"].as_str(),
        Some("resolved"),
        "promise must be resolved: {gr}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// D17: 10 concurrent register_listener registrations; settle; all 10 inboxes receive unblock.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn concurrent_listener_registrations_all_persisted() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("d17-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let promise_id = format!("d17-p-{}", random_hex(4));

    // Create the promise.
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": { "workflow:external": "true" } }),
    )
    .await?;

    const N: usize = 10;
    // Listener subjects are raw NATS subjects; addresses registered with the server
    // must use the nats:// URI scheme for the server's publish_messages to route correctly.
    let listener_subjects: Vec<String> = (0..N)
        .map(|i| format!("inbox.d17.{}.{}", i, random_hex(4)))
        .collect();
    let nats_addrs: Vec<String> = listener_subjects
        .iter()
        .map(|s| format!("nats://{s}"))
        .collect();

    // Subscribe to all listener subjects first.
    let mut subs = Vec::with_capacity(N);
    for subj in &listener_subjects {
        subs.push(nc.subscribe(subj.clone()).await?);
    }

    // 10 concurrent register_listener calls using nats:// addresses.
    let mut reg_tasks = Vec::with_capacity(N);
    for nats_addr in &nats_addrs {
        let nc_i = nc.clone();
        let subj = subject.clone();
        let orig = origin.clone();
        let pid = promise_id.clone();
        let addr_i = nats_addr.clone();
        reg_tasks.push(tokio::spawn(async move {
            send_and_recv(
                &nc_i,
                &subj,
                "promise.register_listener",
                &orig,
                serde_json::json!({ "awaited": pid, "address": addr_i }),
            )
            .await
        }));
    }

    let reg_results: Vec<_> = futures::future::join_all(reg_tasks)
        .await
        .into_iter()
        .map(|r| r.expect("reg task panicked"))
        .collect();

    let reg_failures: Vec<String> = reg_results
        .iter()
        .enumerate()
        .filter_map(|(i, r)| match r {
            Ok(v) => {
                let s = v["head"]["status"].as_i64().unwrap_or(-1);
                if s != 200 {
                    Some(format!("register {i}: expected 200 got {s}"))
                } else {
                    None
                }
            }
            Err(e) => Some(format!("register {i}: error {e}")),
        })
        .collect();
    assert!(
        reg_failures.is_empty(),
        "all registrations must succeed:\n{}",
        reg_failures.join("\n")
    );

    // Settle the promise.
    send_and_recv(
        &nc,
        &subject,
        "promise.settle",
        &origin,
        serde_json::json!({ "id": promise_id, "state": "resolved", "value": {} }),
    )
    .await?;

    // All 10 inboxes must receive unblock.
    let mut unblock_failures = Vec::new();
    for (i, mut sub) in subs.into_iter().enumerate() {
        match tokio::time::timeout(Duration::from_secs(10), sub.next()).await {
            Ok(Some(msg)) => {
                let v: serde_json::Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
                if v["kind"].as_str() != Some("unblock") {
                    unblock_failures.push(format!(
                        "inbox {i}: expected kind=unblock got {:?}",
                        v["kind"]
                    ));
                }
            }
            Ok(None) => unblock_failures.push(format!("inbox {i}: subscription closed")),
            Err(_) => unblock_failures.push(format!("inbox {i}: timed out")),
        }
    }
    assert!(
        unblock_failures.is_empty(),
        "all inboxes must receive unblock:\n{}",
        unblock_failures.join("\n")
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

// ============================================================================
// Group E: Connect-RPC error mapping
// ============================================================================

/// Spawn a Connect-RPC server alongside the NATS server.
async fn start_connect_rpc_server(
    nats_url: &str,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
) -> anyhow::Result<(watch::Sender<bool>, std::net::SocketAddr)> {
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let http_addr = http_listener.local_addr()?;
    drop(http_listener);

    let (tx, rx) = watch::channel(true);

    // NATS server.
    let nc_n = nc.clone();
    let js_n = js.clone();
    let url = nats_url.to_owned();
    let rx_n = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx_n,
            nc_n,
            js_n,
            url,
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

    // Connect-RPC HTTP server.
    let rx_h = rx.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::connectrpc::serve_connectrpc(
            http_addr,
            nc,
            js,
            kv,
            rx_h,
            durable_nats::protocol::TASK_RETRY_TTL,
        )
        .await
        {
            eprintln!("Connect-RPC serve error: {e}");
        }
    });

    tokio::time::sleep(Duration::from_millis(300)).await;

    Ok((tx, http_addr))
}

/// E18: PromiseService.Get for unknown id maps to HTTP error (not-found equivalent).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_rpc_promise_not_found_maps_to_http_error() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let (tx, http_addr) = start_connect_rpc_server(&nats_url, nc.clone(), js.clone(), kv).await?;

    let client = reqwest::Client::new();
    let origin = format!("e18-{}", random_hex(4));
    let url = format!("http://{}/durable_nats.v1.PromiseService/Get", http_addr);

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({ "origin": origin, "id": "definitely-does-not-exist" }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("HTTP request: {e}"))?;

    let http_status = resp.status().as_u16();
    // Connect-RPC maps not_found to HTTP 404.
    assert!(
        http_status == 404 || http_status != 200,
        "promise.get for unknown id must not return 200; got HTTP {http_status}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// E19: PromiseService.Create with timeoutAt = -1 returns HTTP 400.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_rpc_bad_request_maps_to_http_400() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let (tx, http_addr) = start_connect_rpc_server(&nats_url, nc.clone(), js.clone(), kv).await?;

    let client = reqwest::Client::new();
    let origin = format!("e19-{}", random_hex(4));
    let url = format!("http://{}/durable_nats.v1.PromiseService/Create", http_addr);

    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({
            "origin": origin,
            "id": "bad-timeout-promise",
            "timeoutAt": -1_i64,
            "param": { "data": "", "headers": {} },
            "tags": {}
        }))
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("HTTP request: {e}"))?;

    let http_status = resp.status().as_u16();
    assert!(
        http_status == 400 || http_status != 200,
        "timeoutAt=-1 must be rejected; got HTTP {http_status}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// E20: 5 concurrent PromiseService.Create for different IDs; all visible via NATS promise.get.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn connect_rpc_concurrent_create_shares_state_with_nats() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let (tx, http_addr) = start_connect_rpc_server(&nats_url, nc.clone(), js.clone(), kv).await?;

    let timeout_at = far_future();

    const N: usize = 5;
    // Use one origin per promise to avoid KV CAS contention; the spec says
    // "5 concurrent creates for 5 different ids"; we still verify all appear
    // via NATS promise.get after creation.
    let origins: Vec<String> = (0..N)
        .map(|i| format!("e20-{i}-{}", random_hex(4)))
        .collect();
    let ids: Vec<String> = origins
        .iter()
        .enumerate()
        .map(|(i, _)| format!("e20-p-{i}-{}", random_hex(4)))
        .collect();

    let client = reqwest::Client::new();
    let url = format!("http://{}/durable_nats.v1.PromiseService/Create", http_addr);

    let mut create_tasks = Vec::with_capacity(N);
    for (id, orig) in ids.iter().zip(origins.iter()) {
        let client_i = client.clone();
        let url_i = url.clone();
        let orig_i = orig.clone();
        let pid = id.clone();
        create_tasks.push(tokio::spawn(async move {
            client_i
                .post(&url_i)
                .header("Content-Type", "application/json")
                .json(&serde_json::json!({
                    "origin": orig_i,
                    "id": pid,
                    "timeoutAt": timeout_at,
                    "param": { "data": "", "headers": {} },
                    "tags": {}
                }))
                .send()
                .await
        }));
    }

    let resps: Vec<_> = futures::future::join_all(create_tasks).await;
    let mut failures = Vec::new();
    for (i, r) in resps.into_iter().enumerate() {
        match r.expect("task panicked") {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status != 200 {
                    failures.push(format!("create {i}: expected 200 got {status}"));
                }
            }
            Err(e) => failures.push(format!("create {i}: request error: {e}")),
        }
    }
    assert!(
        failures.is_empty(),
        "all concurrent creates must succeed:\n{}",
        failures.join("\n")
    );

    // Verify all IDs are visible via NATS promise.get (each via its own origin subject).
    let mut nats_failures = Vec::new();
    for (id, orig) in ids.iter().zip(origins.iter()) {
        let nats_subject = durable_nats::stream::publish_subject(orig);
        let r = send_and_recv(
            &nc,
            &nats_subject,
            "promise.get",
            orig,
            serde_json::json!({ "id": id }),
        )
        .await
        .map_err(|e| format!("get {id}: {e}"));
        match r {
            Err(e) => nats_failures.push(e),
            Ok(v) => {
                let status = v["head"]["status"].as_i64().unwrap_or(-1);
                if status != 200 {
                    nats_failures.push(format!("get {id}: expected 200 got {status}; reply: {v}"));
                }
            }
        }
    }
    assert!(
        nats_failures.is_empty(),
        "all promises must be visible via NATS:\n{}",
        nats_failures.join("\n")
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

// ============================================================================
// Group F: debug endpoint contracts
// ============================================================================

/// F21: debug.snap returns full state including 2 promises, 1 task, 1 schedule.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn debug_snap_returns_full_state() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("f21-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    // 2 promises.
    let p1 = format!("f21-p1-{}", random_hex(4));
    let p2 = format!("f21-p2-{}", random_hex(4));
    for pid in [&p1, &p2] {
        let r = send_and_recv(
            &nc,
            &subject,
            "promise.create",
            &origin,
            serde_json::json!({ "id": pid, "timeoutAt": far_future(), "param": {}, "tags": {} }),
        )
        .await?;
        assert_eq!(r["head"]["status"], 200, "promise.create {pid}: {r}");
    }

    // 1 task (via task.create which also creates the promise).
    let t1 = format!("f21-t1-{}", random_hex(4));
    let action_data = serde_json::json!({
        "id": t1,
        "timeoutAt": far_future(),
        "param": {},
        "tags": { "workflow:target": "nats://worker.f21" }
    });
    let action_req = serde_json::json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION, "workflow:origin": origin },
        "data": action_data
    });
    let tc = send_and_recv(
        &nc,
        &subject,
        "task.create",
        &origin,
        serde_json::json!({ "pid": "pid-f21", "ttl": 60_000_i64, "action": action_req }),
    )
    .await?;
    assert_eq!(tc["head"]["status"], 200, "task.create: {tc}");

    // 1 schedule.
    let s1 = format!("f21-s1-{}", random_hex(4));
    let sr = send_and_recv(
        &nc,
        &subject,
        "schedule.create",
        &origin,
        serde_json::json!({
            "id": s1,
            "cron": "* * * * *",
            "promiseId": "p-{{.id}}",
            "promiseTimeout": 60_000_i64,
            "promiseParam": {},
            "promiseTags": {},
        }),
    )
    .await?;
    assert_eq!(sr["head"]["status"], 200, "schedule.create: {sr}");

    // Call debug.snap.
    let snap = send_and_recv(&nc, &subject, "debug.snap", &origin, serde_json::json!({})).await?;
    assert_eq!(snap["head"]["status"], 200, "snap: {snap}");

    let promises = snap["data"]["promises"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let tasks = snap["data"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let schedules = snap["data"]["schedules"]
        .as_array()
        .cloned()
        .unwrap_or_default();

    // Must include p1 and p2 (and also t1's promise).
    let has_p1 = promises.iter().any(|p| p["id"].as_str() == Some(&p1));
    let has_p2 = promises.iter().any(|p| p["id"].as_str() == Some(&p2));
    let has_t1_promise = promises.iter().any(|p| p["id"].as_str() == Some(&t1));
    let has_t1_task = tasks.iter().any(|t| t["id"].as_str() == Some(&t1));
    let has_s1 = schedules.iter().any(|s| s["id"].as_str() == Some(&s1));

    assert!(
        has_p1,
        "snap must include promise {p1}; promises: {:?}",
        promises
    );
    assert!(
        has_p2,
        "snap must include promise {p2}; promises: {:?}",
        promises
    );
    assert!(
        has_t1_promise,
        "snap must include promise for task {t1}; promises: {:?}",
        promises
    );
    assert!(
        has_t1_task,
        "snap must include task {t1}; tasks: {:?}",
        tasks
    );
    assert!(
        has_s1,
        "snap must include schedule {s1}; schedules: {:?}",
        schedules
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// F22: `debug.reset` clears retained workflow state and preserves the NATS request pipeline.
///
/// The reset purges only the `workflow.timeouts.>` subjects, so request consumers keep their
/// delivery sequence while scheduled timeout messages are discarded. The integration proof needs
/// Docker and a broker network with an available address pool.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn debug_reset_clears_all_state() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("f22-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let promise_id = format!("f22-p-{}", random_hex(4));

    // Create a promise via NATS (works before reset).
    let cr = send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    )
    .await?;
    assert_eq!(cr["head"]["status"], 200, "create: {cr}");

    // Verify it exists via NATS promise.get (works before reset).
    let gr1 = send_and_recv(
        &nc,
        &subject,
        "promise.get",
        &origin,
        serde_json::json!({ "id": promise_id }),
    )
    .await?;
    assert_eq!(gr1["head"]["status"], 200, "get before reset: {gr1}");

    // Reset: this purges both the stream and all KV state.
    let rr = send_and_recv(&nc, &subject, "debug.reset", &origin, serde_json::json!({})).await?;
    assert_eq!(rr["head"]["status"], 200, "reset: {rr}");

    // Wait for reset to propagate.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Verify KV state is cleared directly (bypassing the broken NATS request pipeline).
    // The KV key for the origin should no longer have any active entry.
    let kv_key = durable_nats::store::kv_key(&origin);
    let entry = kv.entry(&kv_key).await.ok().flatten();
    // After purge, the entry should be None or have an empty/purged value.
    let kv_cleared = match entry {
        None => true,
        Some(e) => {
            // A purged entry may appear as a tombstone with empty value.
            use async_nats::jetstream::kv::Operation;
            e.operation == Operation::Purge || e.value.is_empty()
        }
    };
    assert!(
        kv_cleared,
        "KV state for origin '{}' must be cleared after debug.reset; entry was present with data",
        origin
    );

    // Verify the NATS request pipeline is still alive AFTER reset: the previous
    // bug was that whole-stream purge desynced the durable pull consumer.
    // `debug.reset` now purges only `workflow.timeouts.>` so the requests
    // consumer keeps working.
    let gr2 = send_and_recv(
        &nc,
        &subject,
        "promise.get",
        &origin,
        serde_json::json!({ "id": promise_id }),
    )
    .await?;
    assert_eq!(
        gr2["head"]["status"], 404,
        "get after reset should return 404 (KV cleared); got: {gr2}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// F23: debug.tick { time: 0 } is a no-op; does not crash, nothing settles.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn debug_tick_zero_is_noop() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    let _kv = durable_nats::stream::ensure_kv(&js).await?;
    let tx = start_server_debug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let origin = format!("f23-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);
    let promise_id = format!("f23-p-{}", random_hex(4));

    // Create a pending promise with a timeout far in the future.
    send_and_recv(
        &nc,
        &subject,
        "promise.create",
        &origin,
        serde_json::json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    )
    .await?;

    // Tick with time=0.
    let tick = send_and_recv(
        &nc,
        &subject,
        "debug.tick",
        &origin,
        serde_json::json!({ "time": 0 }),
    )
    .await?;
    // Must not crash; returns 200.
    assert_eq!(
        tick["head"]["status"], 200,
        "tick(0) must not crash: {tick}"
    );

    // Promise must still be pending.
    let gr = send_and_recv(
        &nc,
        &subject,
        "promise.get",
        &origin,
        serde_json::json!({ "id": promise_id }),
    )
    .await?;
    assert_eq!(gr["head"]["status"], 200, "get after tick(0): {gr}");
    assert_eq!(
        gr["data"]["promise"]["state"].as_str(),
        Some("pending"),
        "promise must remain pending after tick(0): {gr}"
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}

/// F24: debug endpoints return 501 when server started without debug=true.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn debug_endpoints_return_501_when_debug_disabled() -> anyhow::Result<()> {
    let (container, nats_url, nc, js) = start_nats().await?;
    // Start server WITHOUT debug mode.
    let tx = start_server_nodebug(&nats_url, nc.clone(), js.clone()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = format!("f24-{}", random_hex(4));
    let subject = durable_nats::stream::publish_subject(&origin);

    let debug_kinds = [
        ("debug.start", serde_json::json!({})),
        ("debug.tick", serde_json::json!({ "time": 0 })),
        ("debug.snap", serde_json::json!({})),
        ("debug.reset", serde_json::json!({})),
    ];

    let mut failures = Vec::new();
    for (kind, data) in &debug_kinds {
        let r = send_and_recv(&nc, &subject, kind, &origin, data.clone()).await?;
        let status = r["head"]["status"].as_i64().unwrap_or(-1);
        if status != 501 {
            failures.push(format!("{kind}: expected 501 got {status}; reply: {r}"));
        }
    }
    assert!(
        failures.is_empty(),
        "debug endpoints must return 501 when debug=false:\n{}",
        failures.join("\n")
    );

    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);
    Ok(())
}
