use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request_with_io, ExecuteOptions, NatsIo};
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::state_blob::check_state_budget;
use durable_nats::store::{load_state_direct, OriginState, PayloadLimit};
use futures::StreamExt;
use serde_json::{json, value::RawValue, Value};
#[path = "common/catchup_broker.rs"]
mod catchup_broker;

#[tokio::test]
#[ignore = "requires Docker"]
async fn real_broker_catches_up_every_occurrence_within_the_existing_payload_cap(
) -> anyhow::Result<()> {
    let (_container, client) = catchup_broker::broker().await?;
    let limit = PayloadLimit::from_max_payload(client.server_info().max_payload);
    let jetstream = async_nats::jetstream::new(client.clone());
    durable_nats::stream::ensure_stream(&jetstream, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&jetstream).await?;
    let origin = "live-catchup";
    let head = RequestHead {
        corr_id: "live-catchup".into(),
        version: VERSION.into(),
        origin: origin.into(),
        debug_time: None,
    };
    let mut state = OriginState::new(origin);
    let create = RawRequest { kind: "schedule.create".into(), head: head.clone(), data: RawValue::from_string(json!({
        "id": "seconds", "cron": "* * * * * *", "promiseId": "run-{{.timestamp}}", "promiseTimeout": 120_000
    }).to_string())? };
    let created =
        durable_nats::handler::dispatch(&mut state, &create, None, None, 0, false).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&created)?["head"]["status"],
        200
    );
    state.timeouts.clear();
    check_state_budget(&state, limit)?;
    kv.create(
        durable_nats::store::kv_key(origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;
    let token = state.schedules["seconds"].token.clone();
    let timeout = RawRequest {
        kind: "schedule.timeout".into(),
        head,
        data: RawValue::from_string(json!({"id": "seconds", "token": token}).to_string())?,
    };
    let io = NatsIo {
        nc: &client,
        js: &jetstream,
        kv: &kv,
    };
    let clock = ServerClock::with_local_source(|| 60_000);
    let recovery = OutboxRecovery::new();
    for _ in 0..2 {
        execute_request_with_io(
            &io,
            Some(&jetstream),
            &mut HashMap::new(),
            origin,
            &timeout,
            ExecuteOptions {
                now: 60_000,
                headers: None,
                debug: false,
                publish_outbox: true,
                server_url: "",
                retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
                clock: &clock,
                recovery: &recovery,
            },
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    }
    let consumer = durable_nats::stream::subscribe(&jetstream, &[0])
        .await?
        .pop()
        .unwrap();
    let mut messages = consumer.messages().await?;
    let mut fired = BTreeSet::new();
    for _ in 0..60 {
        let message = tokio::time::timeout(Duration::from_secs(5), messages.next())
            .await?
            .unwrap()?;
        let body: Value = serde_json::from_slice(&message.payload)?;
        assert_eq!(body["kind"], "promise.create");
        assert_eq!(body["head"]["workflow:origin"], origin);
        let timestamp = body["head"]["workflow:debug_time"].as_i64().unwrap();
        assert!(fired.insert(timestamp), "duplicate occurrence");
        assert_eq!(body["data"]["id"], format!("run-{timestamp}"));
        assert_eq!(body["data"]["timeoutAt"], timestamp + 120_000);
        message
            .ack()
            .await
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    }
    assert_eq!(fired, (1_000..=60_000).step_by(1_000).collect());
    assert!(
        tokio::time::timeout(Duration::from_millis(300), messages.next())
            .await
            .is_err()
    );
    let (stored, _) = load_state_direct(&kv, origin).await?.unwrap();
    assert_eq!(stored.schedules["seconds"].next_run_at, 61_000);
    assert_eq!(stored.schedules["seconds"].last_run_at, Some(60_000));
    assert!(stored.schedules["seconds"].catch_up_until.is_none());
    assert!(stored.messages.is_empty());
    check_state_budget(&stored, limit)?;
    Ok(())
}
