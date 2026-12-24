use durable_nats::protocol::{DebugTickData, RawRequest, RequestHead, VERSION};
use durable_nats::store::{load_state_direct, OriginState, PayloadLimit};
use serde_json::{json, value::RawValue, Value};
#[path = "common/catchup_broker.rs"]
mod catchup_broker;

fn head() -> RequestHead {
    RequestHead {
        corr_id: "bounded-tick".into(),
        version: VERSION.into(),
        origin: "debug-catchup".into(),
        debug_time: None,
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn debug_ticks_commit_bounded_catch_up_steps_at_the_same_virtual_time() -> anyhow::Result<()>
{
    let (_container, client) = catchup_broker::broker().await?;
    let limit = PayloadLimit::from_max_payload(client.server_info().max_payload);
    let kv = durable_nats::stream::ensure_kv(&async_nats::jetstream::new(client)).await?;
    let mut state = OriginState::new(&head().origin);
    let request = RawRequest { kind: "schedule.create".into(), head: head(), data: RawValue::from_string(json!({
        "id": "seconds", "cron": "* * * * * *", "promiseId": "run-{{.timestamp}}", "promiseTimeout": 0
    }).to_string())? };
    let response =
        durable_nats::handler::dispatch(&mut state, &request, None, None, 0, true).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&response)?["head"]["status"],
        200
    );
    state.timeouts.clear();
    durable_nats::state_blob::check_state_budget(&state, limit)?;
    kv.create(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;

    let response: Value = serde_json::from_slice(
        &durable_nats::debug::handle_debug_tick(&kv, &head(), &DebugTickData { time: 60_000 })
            .await,
    )?;
    assert_eq!(response["head"]["status"], 200, "{response}");
    let (first, _) = load_state_direct(&kv, &head().origin).await?.unwrap();
    assert!(!first.promises.is_empty() && first.promises.len() < 60,
        "one runtime tick must commit a finite catch-up batch, not materialize the entire backlog: {}", first.promises.len());
    assert_eq!(first.schedules["seconds"].catch_up_until, Some(60_000));
    durable_nats::state_blob::check_state_budget(&first, limit)?;

    for _ in 0..60 {
        let (stored, _) = load_state_direct(&kv, &head().origin).await?.unwrap();
        if stored.schedules["seconds"].catch_up_until.is_none() {
            break;
        }
        let response: Value = serde_json::from_slice(
            &durable_nats::debug::handle_debug_tick(&kv, &head(), &DebugTickData { time: 60_000 })
                .await,
        )?;
        assert_eq!(response["head"]["status"], 200, "{response}");
    }
    let (stored, _) = load_state_direct(&kv, &head().origin).await?.unwrap();
    assert_eq!(stored.promises.len(), 60);
    for fired_at in (1_000..=60_000).step_by(1_000) {
        let promise = &stored.promises[&format!("run-{fired_at}")];
        assert_eq!(promise.created_at, fired_at);
        assert_eq!(promise.timeout_at, fired_at);
        assert_eq!(promise.state, "rejected_timedout");
    }
    assert_eq!(stored.schedules["seconds"].last_run_at, Some(60_000));
    assert_eq!(stored.schedules["seconds"].next_run_at, 61_000);
    assert!(stored.schedules["seconds"].catch_up_until.is_none());
    assert!(stored.messages.is_empty());
    durable_nats::state_blob::check_state_budget(&stored, limit)?;
    Ok(())
}
