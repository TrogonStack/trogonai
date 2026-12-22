use durable_nats::handler::dispatch;
use durable_nats::protocol::{DebugTickData, RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use serde_json::{json, value::RawValue, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

fn head() -> RequestHead {
    RequestHead {
        corr_id: "tick-delivery".to_owned(),
        version: VERSION.to_owned(),
        origin: "tick-origin".to_owned(),
        debug_time: None,
    }
}

fn request(state: &mut OriginState, kind: &str, data: Value) {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: head(),
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    let response = dispatch(state, &req, None, None, 1_000, true).unwrap();
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn same_origin_tick_keeps_old_notifications_and_new_worker_dispatches_in_order(
) -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc);
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("tick-origin");
    request(
        &mut state,
        "promise.create",
        json!({"id": "external", "timeoutAt": 600_000, "tags": {"workflow:external": "true"}}),
    );
    request(
        &mut state,
        "promise.register_listener",
        json!({"awaited": "external", "address": "nats://Listener.MixedCase"}),
    );
    request(
        &mut state,
        "promise.settle",
        json!({"id": "external", "state": "resolved"}),
    );
    request(
        &mut state,
        "schedule.create",
        json!({
            "id": "schedule", "cron": "* * * * *", "promiseId": "run-{{.timestamp}}", "promiseTimeout": 600_000,
            "promiseTags": {"workflow:target": "nats://Worker.MixedCase"}
        }),
    );
    let fired_at = state.schedules["schedule"].next_run_at;
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;

    let response =
        durable_nats::debug::handle_debug_tick(&kv, &head(), &DebugTickData { time: fired_at + 1 })
            .await;

    let response: Value = serde_json::from_slice(&response)?;
    assert_eq!(response["head"]["status"], 200, "{response}");
    let (stored, _) = durable_nats::store::load_state_direct(&kv, "tick-origin")
        .await?
        .unwrap();
    assert_eq!(
        stored
            .promises
            .get(&format!("run-{fired_at}"))
            .expect("an earlier notification must not block a scheduled run")
            .created_at,
        fired_at
    );
    let kinds: Vec<String> = stored
        .messages
        .iter()
        .map(|message| {
            serde_json::from_str::<Value>(message.message.get()).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(kinds, ["unblock", "execute"]);
    assert_eq!(stored.messages[0].address, "nats://Listener.MixedCase");
    assert_eq!(stored.messages[1].address, "nats://Worker.MixedCase");
    assert!(stored.messages.iter().all(|message| !message.confirm));
    let next = fired_at + 60_000;
    let deadline = next + 600_000;
    let response =
        durable_nats::debug::handle_debug_tick(&kv, &head(), &DebugTickData { time: deadline })
            .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&response)?["head"]["status"],
        200
    );
    let (stored, _) = durable_nats::store::load_state_direct(&kv, "tick-origin")
        .await?
        .unwrap();
    let id = format!("run-{next}");
    let expired = &stored.promises[&id];
    assert_eq!(expired.created_at, next);
    assert_eq!(expired.settled_at, Some(deadline));
    assert_eq!(stored.tasks[&id].state, "fulfilled");
    assert!(stored
        .messages
        .iter()
        .all(|m| m.key != format!("execute:{id}")));
    Ok(())
}
