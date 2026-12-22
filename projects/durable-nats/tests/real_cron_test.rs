//! Debug-clock cron schedule firing through the real server transport.
//!
//! Verifies that after `schedule.create`, a `debug.tick` at time T >= nextRunAt
//! causes the server to fire the schedule and create a promise for that tick.
//!
//! The `debug.tick` path exercises the schedule-timeout -> promise-create
//! chain with controlled time. Native broker delivery is covered separately
//! by timer_origin_live_test.rs and timer_publish_failure_test.rs.
//!
//! Flow:
//!   1. Start NATS 2.14.6 + embedded durable-nats server (debug=true).
//!   2. `schedule.create` with cron `* * * * *` (every minute) to get `nextRunAt`.
//!   3. Send `debug.tick` at time `nextRunAt + 1` to trigger the first cron tick.
//!   4. Compute the expected promise ID from the template + fired timestamp.
//!   5. Poll `promise.get` for that promise ID; assert it exists.
//!   6. `schedule.delete`.
//!
//! Requires Docker. Run with:
//!   cargo test --test real_cron_test -- --include-ignored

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

// ─── Wire helpers (mirrors cmd/client.rs) ─────────────────────────────────────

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

/// Send an envelope on `origin`'s publish subject and await the reply.
async fn request(
    nc: &async_nats::Client,
    origin: &str,
    kind: &str,
    data_json: &str,
) -> serde_json::Value {
    let raw_data = RawValue::from_string(data_json.to_owned()).unwrap();
    let env = Envelope {
        kind: kind.to_owned(),
        head: Head {
            corr_id: new_corr_id(),
            version: durable_nats::protocol::VERSION.to_owned(),
            origin: origin.to_owned(),
        },
        data: raw_data,
    };
    let body = serde_json::to_vec(&env).unwrap();

    let inbox = nc.new_inbox();
    let mut sub = nc.subscribe(inbox.clone()).await.unwrap();

    let subject = durable_nats::stream::publish_subject(origin);
    let mut headers = HeaderMap::new();
    headers.insert("Workflow-Reply-To", inbox.as_str());

    nc.publish_with_headers(subject, headers, body.into())
        .await
        .unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(15), sub.next())
        .await
        .expect("timed out waiting for reply")
        .expect("subscription closed");

    serde_json::from_slice(&msg.payload).expect("decode reply")
}

// ─── Test ─────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker"]
async fn real_cron_schedule_fires_promise_on_debug_tick() {
    // 1. Start NATS 2.14.6 container.
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::Duration {
                length: Duration::from_secs(3),
            })
            .with_cmd(["-js"])
            .with_startup_timeout(Duration::from_secs(30))
    })
    .await
    .expect("start NATS container");

    let host_port = published_port(&container, 4222).await;
    let nats_url = format!("nats://127.0.0.1:{host_port}");

    tokio::time::sleep(Duration::from_millis(500)).await;

    // 2. Connect and bootstrap the JetStream stream.
    let nc = {
        let __nats_address = &nats_url;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }
    .expect("connect NATS");
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1)
        .await
        .expect("ensure stream");

    // 3. Spawn the durable-nats server in-process with debug=true.
    let (tx, rx) = watch::channel(true);
    let nc_srv = nc.clone();
    let js_srv = js.clone();
    let nats_url_srv = nats_url.clone();
    tokio::spawn(async move {
        if let Err(e) = durable_nats::server::serve(
            rx,
            nc_srv,
            js_srv,
            nats_url_srv,
            durable_nats::protocol::TASK_RETRY_TTL,
            1,
            vec![],
            true, // debug=true enables debug.tick endpoint
        )
        .await
        {
            eprintln!("server error: {e}");
        }
    });

    tokio::time::sleep(Duration::from_millis(200)).await;

    let origin = "cron-test";
    let schedule_id = "every-minute-e2e";

    // Template uses {{.timestamp}} so each tick gets a unique promise ID.
    let promise_template = format!("cron-fired-{schedule_id}-{{{{.timestamp}}}}");
    let promise_timeout = chrono::Utc::now().timestamp_millis() + 120_000;

    // 4. Create the schedule (every-minute cron; we'll use debug.tick to fire it).
    let create_data = serde_json::json!({
        "id": schedule_id,
        "cron": "* * * * *",
        "promiseId": promise_template,
        "promiseTimeout": promise_timeout,
        "promiseParam": {},
        "promiseTags": {}
    });

    let create_reply = request(&nc, origin, "schedule.create", &create_data.to_string()).await;
    let create_status = create_reply["head"]["status"].as_i64().unwrap_or(0);
    assert_eq!(create_status, 200, "schedule.create failed: {create_reply}");

    // Extract nextRunAt (ms): the first cron tick timestamp.
    let next_run_at_ms = create_reply["data"]["schedule"]["nextRunAt"]
        .as_i64()
        .expect("nextRunAt must be present in schedule.create response");

    // 5. Compute the expected promise ID.
    // eval_promise_id replaces {{.timestamp}} with the fired_at timestamp.
    // In `handle_schedule_timeout`: the first caught-up occurrence fires at
    // fired_at = ss.next_run_at (= next_run_at_ms).
    let expected_promise_id = format!("cron-fired-{schedule_id}-{next_run_at_ms}");

    // 6. Send debug.tick at time next_run_at_ms + 1 to trigger the cron tick.
    // The tick handler fires all schedules whose next_run_at <= tick_time.
    let tick_time = next_run_at_ms + 1;
    let tick_data = serde_json::json!({ "time": tick_time });
    let tick_reply = request(&nc, origin, "debug.tick", &tick_data.to_string()).await;
    let tick_status = tick_reply["head"]["status"].as_i64().unwrap_or(0);
    assert_eq!(tick_status, 200, "debug.tick failed: {tick_reply}");

    // 7. Allow server to process the outgoing promise.create message.
    // The tick handler flushes "confirmed" messages synchronously, so the
    // promise should be created in the server state by now. Give it a moment.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // 8. Query promise.get for the fired promise.
    // Scheduled runs stay in the schedule owner's origin, where its worker reads them.
    let get_data = serde_json::json!({ "id": expected_promise_id });
    let get_reply = request(&nc, origin, "promise.get", &get_data.to_string()).await;
    let get_status = get_reply["head"]["status"].as_i64().unwrap_or(0);

    // 9. Delete the schedule.
    let delete_data = serde_json::json!({ "id": schedule_id });
    let delete_reply = request(&nc, origin, "schedule.delete", &delete_data.to_string()).await;
    let delete_status = delete_reply["head"]["status"].as_i64().unwrap_or(0);
    assert!(
        delete_status == 200 || delete_status == 204,
        "schedule.delete failed: {delete_reply}"
    );

    // 10. Stop server.
    let _ = tx.send(false);
    nc.flush().await.ok();
    drop(container);

    // Assert after cleanup so we always clean up even on failure.
    assert_eq!(
        get_status, 200,
        "expected promise '{expected_promise_id}' to exist after debug.tick at {tick_time}; got: {get_reply}"
    );
}
