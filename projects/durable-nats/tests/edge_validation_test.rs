//! Edge-case validation and idempotency end-to-end tests.
//!
//! Run with:
//!   cargo test --test edge_validation_test -- --include-ignored --test-threads=1
//!
//! Each test is `#[ignore]` and requires Docker.  The harness is identical to
//! `tests/server_smoke.rs`: spin up a NATS 2.14.6 JetStream container, bootstrap
//! the WORKFLOW stream, and spawn the durable_nats server as a Tokio task.

use std::time::Duration;

use async_nats::HeaderMap;
use futures::StreamExt;
use serde_json::{json, Value as JsonValue};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use tokio::sync::watch;
use trogon_nats::test_support::{published_port, start_tied};

// ---- Shared harness -------------------------------------------------------

struct Server {
    nc: async_nats::Client,
    _shutdown: watch::Sender<bool>,
}

/// Starts a NATS container, bootstraps the stream, and spawns the server.
/// Returns the connected NATS client and a shutdown handle (drop to stop).
async fn start_server() -> anyhow::Result<(Server, testcontainers::ContainerAsync<GenericImage>)> {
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

    let (tx, rx) = watch::channel(true);
    let nc_server = nc.clone();
    let js_server = js.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx,
            nc_server,
            js_server,
            nats_url,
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

    // Give the consumer a moment to be ready.
    tokio::time::sleep(Duration::from_millis(250)).await;

    Ok((Server { nc, _shutdown: tx }, container))
}

/// Publishes a raw JSON body to the server subject for `origin` and waits for
/// the reply envelope.  Returns the parsed JSON reply.
async fn send_raw(
    nc: &async_nats::Client,
    origin: &str,
    body: Vec<u8>,
) -> anyhow::Result<JsonValue> {
    let subject = durable_nats::stream::publish_subject(origin);
    let inbox = nc.new_inbox();
    let mut sub = nc
        .subscribe(inbox.clone())
        .await
        .map_err(|e| anyhow::anyhow!("subscribe: {e}"))?;

    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, body.into())
        .await
        .map_err(|e| anyhow::anyhow!("publish: {e}"))?;

    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for reply"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed before reply"))?;

    let reply: JsonValue =
        serde_json::from_slice(&msg.payload).map_err(|e| anyhow::anyhow!("decode reply: {e}"))?;
    Ok(reply)
}

/// Builds a minimal valid envelope JSON body.
fn make_envelope(kind: &str, origin: &str, data: JsonValue) -> Vec<u8> {
    let corr_id = new_corr_id();
    let env = json!({
        "kind": kind,
        "head": {
            "corrId": corr_id,
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": origin,
        },
        "data": data,
    });
    serde_json::to_vec(&env).unwrap()
}

fn new_corr_id() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

fn unique_id(prefix: &str) -> String {
    use rand::RngCore;
    let mut b = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut b);
    let hex: String = b.iter().map(|byte| format!("{:02x}", byte)).collect();
    format!("{prefix}-{hex}")
}

fn far_future() -> i64 {
    chrono::Utc::now().timestamp_millis() + 10 * 365 * 24 * 3600 * 1000_i64
}

fn assert_status(reply: &JsonValue, expected: i64, ctx: &str) {
    let status = reply["head"]["status"]
        .as_i64()
        .unwrap_or_else(|| panic!("{ctx}: head.status missing in reply: {reply}"));
    assert_eq!(
        status, expected,
        "{ctx}: want {expected}, got {status}; reply: {reply}"
    );
}

// ==========================================================================
// Group A: malformed input (server should return 400)
// ==========================================================================

/// A-1: envelope with empty corrId and empty version → server.rs:203 rejects.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn null_corr_id_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a1");

    // Build envelope with empty corrId and empty version manually (bypassing
    // make_envelope which fills them in).
    let env = json!({
        "kind": "promise.get",
        "head": {
            "corrId": "",
            "version": "",
            "workflow:origin": origin,
        },
        "data": {"id": "whatever"},
    });
    let body = serde_json::to_vec(&env)?;
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "A-1 null_corr_id_rejected");
    Ok(())
}

/// A-2: envelope missing workflow:origin field → server.rs:189 rejects.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn null_origin_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    // We still need to publish to *some* subject; use a real one but with no
    // origin in the head.  Pick an arbitrary subject that will reach the server.
    let fake_origin = unique_id("a2");
    let env = json!({
        "kind": "promise.get",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            // "workflow:origin" intentionally omitted
        },
        "data": {"id": "whatever"},
    });
    let body = serde_json::to_vec(&env)?;
    let reply = send_raw(&srv.nc, &fake_origin, body).await?;
    assert_status(&reply, 400, "A-2 null_origin_rejected");
    Ok(())
}

/// A-3: origin containing a null byte → server.rs:217 rejects.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn origin_with_null_byte_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    // The origin in the head contains \x00; still route via a valid subject.
    let route_origin = unique_id("a3");
    let bad_origin = "bad\x00origin".to_string();
    let env = json!({
        "kind": "promise.get",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": bad_origin,
        },
        "data": {"id": "whatever"},
    });
    let body = serde_json::to_vec(&env)?;
    // The server routes via origin in the head, not the subject; but the
    // message must still land on the stream.  We publish to a valid subject
    // so the message is delivered, then the server reads origin from the head.
    let subject = durable_nats::stream::publish_subject(&route_origin);
    let inbox = srv.nc.new_inbox();
    let mut sub = srv.nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    srv.nc
        .publish_with_headers(subject, headers, body.into())
        .await?;
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed"))?;
    let reply: JsonValue = serde_json::from_slice(&msg.payload)?;
    assert_status(&reply, 400, "A-3 origin_with_null_byte_rejected");
    Ok(())
}

/// A-4: origin of 4097 bytes → server.rs:217 (len > 4096) rejects.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn origin_too_long_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let route_origin = unique_id("a4");
    let long_origin = "x".repeat(4097);
    let env = json!({
        "kind": "promise.get",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
            "workflow:origin": long_origin,
        },
        "data": {"id": "whatever"},
    });
    let body = serde_json::to_vec(&env)?;
    let subject = durable_nats::stream::publish_subject(&route_origin);
    let inbox = srv.nc.new_inbox();
    let mut sub = srv.nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());
    srv.nc
        .publish_with_headers(subject, headers, body.into())
        .await?;
    let msg = tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .map_err(|_| anyhow::anyhow!("timed out"))?
        .ok_or_else(|| anyhow::anyhow!("subscription closed"))?;
    let reply: JsonValue = serde_json::from_slice(&msg.payload)?;
    assert_status(&reply, 400, "A-4 origin_too_long_rejected");
    Ok(())
}

/// A-5: unknown kind → handler.rs:295 falls through to 400.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn unknown_kind_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a5");
    let body = make_envelope("foo.bar", &origin, json!({}));
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "A-5 unknown_kind_rejected");
    Ok(())
}

/// A-6: promise.create with id containing \x00 → validate::no_null_bytes_str.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn promise_id_with_null_byte_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a6");
    let body = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": "bad\x00id",
            "timeoutAt": far_future(),
            "param": {},
            "tags": {},
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "A-6 promise_id_with_null_byte_rejected");
    Ok(())
}

/// A-7: promise.create with timeoutAt = -1 → validate range(min=0) fails.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn negative_timeout_at_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a7");
    let body = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": unique_id("p"),
            "timeoutAt": -1_i64,
            "param": {},
            "tags": {},
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "A-7 negative_timeout_at_rejected");
    Ok(())
}

/// A-8: promise.settle with state = "broken" → validate::promise_settle_state.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn settle_with_unknown_state_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a8");
    let body = make_envelope(
        "promise.settle",
        &origin,
        json!({
            "id": unique_id("p"),
            "state": "broken",
            "value": {},
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "A-8 settle_with_unknown_state_rejected");
    Ok(())
}

/// A-9: tags = JSON null → Tags custom Deserialize rejects null.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn tags_null_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a9");
    // Build the JSON manually so `null` is preserved verbatim.
    let id = unique_id("p");
    let raw = format!(
        r#"{{"kind":"promise.create","head":{{"corrId":"{cid}","version":"{ver}","workflow:origin":"{origin}"}},"data":{{"id":"{id}","timeoutAt":{to},"param":{{}},"tags":null}}}}"#,
        cid = new_corr_id(),
        ver = durable_nats::protocol::VERSION,
        to = far_future(),
    );
    let reply = send_raw(&srv.nc, &origin, raw.into_bytes()).await?;
    assert_status(&reply, 400, "A-9 tags_null_rejected");
    Ok(())
}

/// A-10: param = JSON null → Value custom Deserialize rejects null.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn value_null_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("a10");
    let id = unique_id("p");
    let raw = format!(
        r#"{{"kind":"promise.create","head":{{"corrId":"{cid}","version":"{ver}","workflow:origin":"{origin}"}},"data":{{"id":"{id}","timeoutAt":{to},"param":null,"tags":{{}}}}}}"#,
        cid = new_corr_id(),
        ver = durable_nats::protocol::VERSION,
        to = far_future(),
    );
    let reply = send_raw(&srv.nc, &origin, raw.into_bytes()).await?;
    assert_status(&reply, 400, "A-10 value_null_rejected");
    Ok(())
}

// ==========================================================================
// Group B: business-rule rejections
// ==========================================================================

/// B-11: register_callback with awaiter == awaited → handler.rs:182 → 400.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn register_callback_awaiter_equals_awaited_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b11");
    let same_id = unique_id("p");
    let body = make_envelope(
        "promise.register_callback",
        &origin,
        json!({ "awaiter": same_id, "awaited": same_id }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(
        &reply,
        400,
        "B-11 register_callback_awaiter_equals_awaited_rejected",
    );
    Ok(())
}

/// B-12: register_callback where awaiter exists but has no workflow:target tag → 422.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn register_callback_awaiter_no_target_rejected() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b12");

    // Create awaiter promise (no workflow:target tag).
    let awaiter_id = unique_id("awaiter");
    let create_awaiter = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": awaiter_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create_awaiter).await?;
    assert_status(&r, 200, "B-12 create awaiter");

    // Create awaited promise.
    let awaited_id = unique_id("awaited");
    let create_awaited = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": awaited_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create_awaited).await?;
    assert_status(&r, 200, "B-12 create awaited");

    // Now register callback; awaiter has no target → 422.
    let body = make_envelope(
        "promise.register_callback",
        &origin,
        json!({ "awaiter": awaiter_id, "awaited": awaited_id }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(
        &reply,
        422,
        "B-12 register_callback_awaiter_no_target_rejected",
    );
    Ok(())
}

/// B-13: register_callback where awaiter promise does not exist → 422.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn register_callback_awaiter_not_found() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b13");

    // Create only the awaited promise.
    let awaited_id = unique_id("awaited");
    let create_awaited = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": awaited_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create_awaited).await?;
    assert_status(&r, 200, "B-13 create awaited");

    let body = make_envelope(
        "promise.register_callback",
        &origin,
        json!({ "awaiter": unique_id("nonexistent"), "awaited": awaited_id }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 422, "B-13 register_callback_awaiter_not_found");
    Ok(())
}

/// B-14: register_callback where awaited promise does not exist → 404.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn register_callback_awaited_not_found() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b14");

    // Create only the awaiter promise (with a target so it passes the target check).
    let awaiter_id = unique_id("awaiter");
    let create_awaiter = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": awaiter_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:target": "nats://worker" },
        }),
    );
    let r = send_raw(&srv.nc, &origin, create_awaiter).await?;
    assert_status(&r, 200, "B-14 create awaiter");

    let body = make_envelope(
        "promise.register_callback",
        &origin,
        json!({ "awaiter": awaiter_id, "awaited": unique_id("nonexistent") }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 404, "B-14 register_callback_awaited_not_found");
    Ok(())
}

/// B-15: task.create action.id (the promise being created) is what becomes the task id.
/// The server reads action.data.id as the task id, not a separate top-level field.
/// We confirm that a task.create succeeds and the resulting task.id equals the action promise id.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn task_create_action_id_must_match() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b15");
    let promise_id = unique_id("task-promise");

    // task.create: the action is a nested promise.create envelope.
    let action = json!({
        "kind": "promise.create",
        "head": {
            "corrId": new_corr_id(),
            "version": durable_nats::protocol::VERSION,
        },
        "data": {
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:target": "nats://worker", "workflow:origin": origin },
        },
    });
    let body = make_envelope(
        "task.create",
        &origin,
        json!({
            "pid": "worker-1",
            "ttl": 60000_i64,
            "action": action,
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    // Server creates task with id = action.data.id (the promise id).
    assert_status(&reply, 200, "B-15 task_create_action_id_must_match");
    let task_id = reply["data"]["task"]["id"].as_str().unwrap_or("");
    assert_eq!(
        task_id, promise_id,
        "B-15: task.id must equal action.data.id (promise id), got {task_id}"
    );
    Ok(())
}

/// B-16: task.fence where action promise id equals the task id → handler.rs:110 → 400.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn task_fence_action_id_must_differ() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b16");
    let promise_id = unique_id("fence-p");

    // First create the task/promise.
    let action_create = json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION },
        "data": {
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:target": "nats://worker", "workflow:origin": origin },
        },
    });
    let r = send_raw(
        &srv.nc,
        &origin,
        make_envelope(
            "task.create",
            &origin,
            json!({ "pid": "w1", "ttl": 60000_i64, "action": action_create }),
        ),
    )
    .await?;
    assert_status(&r, 200, "B-16 task.create");
    let version = r["data"]["task"]["version"].as_i64().unwrap_or(0);

    // Now send task.fence with action that targets the SAME promise id → 400.
    let fence_action = json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION },
        "data": {
            "id": promise_id, // same as task id → should be rejected
            "timeoutAt": far_future(),
            "param": {},
            "tags": {},
        },
    });
    let body = make_envelope(
        "task.fence",
        &origin,
        json!({
            "id": promise_id,
            "version": version,
            "action": fence_action,
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 400, "B-16 task_fence_action_id_must_differ");
    Ok(())
}

/// B-17: task.suspend with awaited promise that doesn't exist → 422.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn task_suspend_awaited_not_found_returns_422() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b17");
    let promise_id = unique_id("suspend-p");

    // Create the task/promise.
    let action_create = json!({
        "kind": "promise.create",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION },
        "data": {
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:target": "nats://worker", "workflow:origin": origin },
        },
    });
    let r = send_raw(
        &srv.nc,
        &origin,
        make_envelope(
            "task.create",
            &origin,
            json!({ "pid": "w1", "ttl": 60000_i64, "action": action_create }),
        ),
    )
    .await?;
    assert_status(&r, 200, "B-17 task.create");
    let version = r["data"]["task"]["version"].as_i64().unwrap_or(0);

    let nonexistent_awaited = unique_id("ghost");
    let suspend_action = json!({
        "kind": "promise.register_callback",
        "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION },
        "data": {
            "awaiter": promise_id,
            "awaited": nonexistent_awaited,
        },
    });
    let body = make_envelope(
        "task.suspend",
        &origin,
        json!({
            "id": promise_id,
            "version": version,
            "actions": [suspend_action],
        }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(
        &reply,
        422,
        "B-17 task_suspend_awaited_not_found_returns_422",
    );
    Ok(())
}

/// B-18: task.heartbeat with empty tasks array → 200 (empty array is valid per protocol).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn task_heartbeat_empty_tasks_returns_200() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("b18");
    let body = make_envelope(
        "task.heartbeat",
        &origin,
        json!({ "pid": "worker-1", "tasks": [] }),
    );
    let reply = send_raw(&srv.nc, &origin, body).await?;
    assert_status(&reply, 200, "B-18 task_heartbeat_empty_tasks_returns_200");
    Ok(())
}

// ==========================================================================
// Group C: idempotency
// ==========================================================================

/// C-19: promise.create twice with same id → second call returns the same promise.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn promise_create_twice_same_id_returns_existing() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("c19");
    let promise_id = unique_id("p");

    let body = || {
        make_envelope(
            "promise.create",
            &origin,
            json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
        )
    };

    let r1 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r1, 200, "C-19 first create");
    let created_at_1 = r1["data"]["promise"]["createdAt"].as_i64().unwrap();

    let r2 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r2, 200, "C-19 second create");
    let created_at_2 = r2["data"]["promise"]["createdAt"].as_i64().unwrap();

    assert_eq!(
        created_at_1, created_at_2,
        "C-19: second create must return existing promise with same createdAt"
    );
    assert_eq!(
        r1["data"]["promise"]["id"], r2["data"]["promise"]["id"],
        "C-19: promise id must be identical"
    );
    Ok(())
}

/// C-20: promise.settle twice on a resolved promise → second settle returns 200 with same state.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn promise_settle_twice_idempotent() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("c20");
    let promise_id = unique_id("p");

    // Create promise.
    let create = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "C-20 create");

    let settle = || {
        make_envelope(
            "promise.settle",
            &origin,
            json!({ "id": promise_id, "state": "resolved", "value": {} }),
        )
    };

    let r1 = send_raw(&srv.nc, &origin, settle()).await?;
    assert_status(&r1, 200, "C-20 first settle");
    assert_eq!(
        r1["data"]["promise"]["state"], "resolved",
        "C-20: first settle state"
    );

    let r2 = send_raw(&srv.nc, &origin, settle()).await?;
    assert_status(&r2, 200, "C-20 second settle idempotent");
    assert_eq!(
        r2["data"]["promise"]["state"], "resolved",
        "C-20: second settle state still resolved"
    );
    Ok(())
}

/// C-21: try to resolve a rejected promise → 200 with existing rejected state.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn promise_settle_after_reject_returns_existing() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("c21");
    let promise_id = unique_id("p");

    // Create promise.
    let create = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "C-21 create");

    // Reject it.
    let reject = make_envelope(
        "promise.settle",
        &origin,
        json!({ "id": promise_id, "state": "rejected", "value": {} }),
    );
    let r = send_raw(&srv.nc, &origin, reject).await?;
    assert_status(&r, 200, "C-21 reject");
    assert_eq!(r["data"]["promise"]["state"], "rejected");

    // Try to resolve → server returns 200 with existing rejected state.
    let resolve = make_envelope(
        "promise.settle",
        &origin,
        json!({ "id": promise_id, "state": "resolved", "value": {} }),
    );
    let r2 = send_raw(&srv.nc, &origin, resolve).await?;
    assert_status(&r2, 200, "C-21 resolve after reject");
    assert_eq!(
        r2["data"]["promise"]["state"], "rejected",
        "C-21: state must remain rejected (existing state returned)"
    );
    Ok(())
}

/// C-22: task.create for a promise that already exists in pending state with a target tag.
/// The server re-acquires the pending task (version bump).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn task_create_with_existing_pending_promise_re_acquires() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("c22");
    let promise_id = unique_id("p");

    let action = || {
        json!({
            "kind": "promise.create",
            "head": { "corrId": new_corr_id(), "version": durable_nats::protocol::VERSION },
            "data": {
                "id": promise_id,
                "timeoutAt": far_future(),
                "param": {},
                "tags": { "workflow:target": "nats://worker", "workflow:origin": origin },
            },
        })
    };

    let body = || {
        make_envelope(
            "task.create",
            &origin,
            json!({ "pid": "worker-1", "ttl": 60000_i64, "action": action() }),
        )
    };

    let r1 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r1, 200, "C-22 first task.create");
    let v1 = r1["data"]["task"]["version"].as_i64().unwrap_or(-1);

    // Release task back to pending so second task.create can re-acquire it.
    let release = make_envelope(
        "task.release",
        &origin,
        json!({ "id": promise_id, "version": v1 }),
    );
    let rr = send_raw(&srv.nc, &origin, release).await?;
    assert_status(&rr, 200, "C-22 task.release");

    let r2 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r2, 200, "C-22 second task.create (re-acquire)");
    let v2 = r2["data"]["task"]["version"].as_i64().unwrap_or(-1);

    assert!(
        v2 > v1,
        "C-22: version must be bumped on re-acquire: v1={v1}, v2={v2}"
    );
    Ok(())
}

/// C-23: schedule.create twice with same id → second call returns existing schedule.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn schedule_create_twice_returns_existing() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("c23");
    let schedule_id = unique_id("sched");

    let body = || {
        make_envelope(
            "schedule.create",
            &origin,
            json!({
                "id": schedule_id,
                "cron": "* * * * *",
                "promiseId": "p-{{.id}}-{{.timestamp}}",
                "promiseTimeout": 60000_i64,
                "promiseParam": {},
                "promiseTags": {},
            }),
        )
    };

    let r1 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r1, 200, "C-23 first schedule.create");
    let created_at_1 = r1["data"]["schedule"]["createdAt"].as_i64().unwrap();

    let r2 = send_raw(&srv.nc, &origin, body()).await?;
    assert_status(&r2, 200, "C-23 second schedule.create");
    let created_at_2 = r2["data"]["schedule"]["createdAt"].as_i64().unwrap();

    assert_eq!(
        created_at_1, created_at_2,
        "C-23: second create must return existing schedule with same createdAt"
    );
    Ok(())
}

// ==========================================================================
// Group D: Unicode and large payloads
// ==========================================================================

/// D-24: promise id with non-ASCII UTF-8 (including emoji) → create + get round-trip.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn unicode_promise_id() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("d24");
    let promise_id = format!("über-promise-🚀-{}", unique_id("x"));

    let create = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "D-24 create unicode id");
    assert_eq!(
        r["data"]["promise"]["id"], promise_id,
        "D-24: id round-trip"
    );

    let get = make_envelope("promise.get", &origin, json!({ "id": promise_id }));
    let r2 = send_raw(&srv.nc, &origin, get).await?;
    assert_status(&r2, 200, "D-24 get unicode id");
    assert_eq!(
        r2["data"]["promise"]["id"], promise_id,
        "D-24: get id round-trip"
    );
    Ok(())
}

/// D-25: origin with non-ASCII UTF-8 → round-trip create and get.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn unicode_origin() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = format!("über-origin-🌍-{}", unique_id("y"));
    let promise_id = unique_id("p");

    let create = make_envelope(
        "promise.create",
        &origin,
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "D-25 unicode origin create");

    let get = make_envelope("promise.get", &origin, json!({ "id": promise_id }));
    let r2 = send_raw(&srv.nc, &origin, get).await?;
    assert_status(&r2, 200, "D-25 unicode origin get");
    Ok(())
}

/// D-26: Value.data containing base64'd JSON with emoji → round-trip.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn unicode_in_value_data() -> anyhow::Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (srv, _c) = start_server().await?;
    let origin = unique_id("d26");
    let promise_id = unique_id("p");
    let payload = r#"{"msg":"hello 🎉 world","val":42}"#;
    let b64 = STANDARD.encode(payload.as_bytes());

    let create = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": { "data": b64 },
            "tags": {},
        }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "D-26 create with emoji data");
    assert_eq!(
        r["data"]["promise"]["param"]["data"], b64,
        "D-26: param.data round-trip"
    );

    let get = make_envelope("promise.get", &origin, json!({ "id": promise_id }));
    let r2 = send_raw(&srv.nc, &origin, get).await?;
    assert_status(&r2, 200, "D-26 get");
    assert_eq!(
        r2["data"]["promise"]["param"]["data"], b64,
        "D-26: get param.data"
    );
    Ok(())
}

/// D-27: promise.create with 512 KB base64 param.data → 200 (NATS default max_payload 1 MB).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn large_payload_512kb() -> anyhow::Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (srv, _c) = start_server().await?;
    let origin = unique_id("d27");
    let promise_id = unique_id("p");
    // 512 KB of raw bytes → base64 encoded will be ~683 KB, safely under 1 MB.
    let raw = vec![0xABu8; 512 * 1024];
    let b64 = STANDARD.encode(&raw);

    let create = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": { "data": b64 },
            "tags": {},
        }),
    );
    let r = send_raw(&srv.nc, &origin, create).await?;
    assert_status(&r, 200, "D-27 large_payload_512kb");
    Ok(())
}

/// D-28: promise.create with 2 MB param.data → expect NATS publish error OR 400.
///
/// NATS default max_payload is 1 MB.  A 2 MB payload will be rejected at the
/// NATS client layer before the server ever sees it, so `publish_with_headers`
/// itself returns an error.  We assert that an error occurs (either a publish
/// error from async_nats OR a 400 from the server if NATS is configured with a
/// higher limit).  This is the only test where `send_raw` is not used, because
/// the publish may fail before a reply arrives.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn oversized_payload_2mb_rejected() -> anyhow::Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (srv, _c) = start_server().await?;
    let origin = unique_id("d28");
    let promise_id = unique_id("p");
    // 2 MB raw → ~2.7 MB base64.
    let raw = vec![0xCCu8; 2 * 1024 * 1024];
    let b64 = STANDARD.encode(&raw);

    let body = make_envelope(
        "promise.create",
        &origin,
        json!({
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": { "data": b64 },
            "tags": {},
        }),
    );

    let subject = durable_nats::stream::publish_subject(&origin);
    let inbox = srv.nc.new_inbox();
    let mut sub = srv.nc.subscribe(inbox.clone()).await?;
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    let publish_result = srv
        .nc
        .publish_with_headers(subject, headers, body.into())
        .await;

    if let Err(publish_err) = publish_result {
        // NATS rejected the payload at the client layer (max_payload exceeded).
        // This is the expected path with default NATS configuration.
        // Document: the error comes from async_nats before the server sees the message.
        let _ = publish_err;
        return Ok(());
    }

    // If the publish succeeded (NATS configured with higher max_payload), wait
    // for a server reply and assert it is either 400 or a server-level error.
    match tokio::time::timeout(Duration::from_secs(5), sub.next()).await {
        Ok(Some(msg)) => {
            let reply: JsonValue = serde_json::from_slice(&msg.payload)?;
            let status = reply["head"]["status"].as_i64().unwrap_or(-1);
            assert!(
                status == 400 || status == 413,
                "D-28: oversized payload should be rejected by server (got {status})"
            );
        }
        Ok(None) | Err(_) => {
            // Timeout or closed subscription; server may have dropped the message.
            // Either outcome is acceptable for an oversized payload.
        }
    }
    Ok(())
}

// ==========================================================================
// Group E: JSON-null custom-deserialize edge cases
// ==========================================================================

/// E-29: param = {} (empty Value) → server accepts.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn value_explicit_empty_object_accepted() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("e29");
    let promise_id = unique_id("p");

    let raw = format!(
        r#"{{"kind":"promise.create","head":{{"corrId":"{cid}","version":"{ver}","workflow:origin":"{origin}"}},"data":{{"id":"{pid}","timeoutAt":{to},"param":{{}},"tags":{{}}}}}}"#,
        cid = new_corr_id(),
        ver = durable_nats::protocol::VERSION,
        pid = promise_id,
        to = far_future(),
    );
    let reply = send_raw(&srv.nc, &origin, raw.into_bytes()).await?;
    assert_status(&reply, 200, "E-29 value_explicit_empty_object_accepted");
    assert_eq!(
        reply["data"]["promise"]["id"], promise_id,
        "E-29: promise id"
    );
    Ok(())
}

/// E-30: tags = {} (empty Tags) → server accepts.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn tags_empty_object_accepted() -> anyhow::Result<()> {
    let (srv, _c) = start_server().await?;
    let origin = unique_id("e30");
    let promise_id = unique_id("p");

    let raw = format!(
        r#"{{"kind":"promise.create","head":{{"corrId":"{cid}","version":"{ver}","workflow:origin":"{origin}"}},"data":{{"id":"{pid}","timeoutAt":{to},"param":{{}},"tags":{{}}}}}}"#,
        cid = new_corr_id(),
        ver = durable_nats::protocol::VERSION,
        pid = promise_id,
        to = far_future(),
    );
    let reply = send_raw(&srv.nc, &origin, raw.into_bytes()).await?;
    assert_status(&reply, 200, "E-30 tags_empty_object_accepted");
    assert_eq!(
        reply["data"]["promise"]["id"], promise_id,
        "E-30: promise id"
    );
    Ok(())
}
