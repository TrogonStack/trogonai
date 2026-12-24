use std::collections::HashMap;
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{flush_outbox, NatsIo, OutboxStatus, PipelineIo};
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use futures::StreamExt;
use rand::RngCore;
use serde_json::{json, value::RawValue, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

async fn broker() -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::Client,
    async_nats::jetstream::Context,
)> {
    let mut suffix = [0_u8; 6];
    rand::thread_rng().fill_bytes(&mut suffix);
    let network = suffix
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let network = format!("durable-timer-{network}");
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
            .with_network(network.clone())
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc =
        trogon_nats::test_support::connect_nats_when_ready!(format!("nats://127.0.0.1:{port}"))?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    Ok((container, nc, js))
}

fn request(state: &mut OriginState, kind: &str, data: Value) {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "timer-isolation".to_owned(),
            version: VERSION.to_owned(),
            origin: state.origin.clone(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    let response = durable_nats::handler::dispatch(
        state,
        &req,
        None,
        None,
        chrono::Utc::now().timestamp_millis(),
        false,
    )
    .unwrap();
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
}

async fn publish(
    js: &async_nats::jetstream::Context,
    state: &mut OriginState,
) -> anyhow::Result<()> {
    durable_nats::server::publish_timeouts(js, &state.timeouts).await?;
    state.timeouts.clear();
    Ok(())
}

async fn timeout_message(
    sub: &async_nats::jetstream::consumer::PullConsumer,
    kind: &str,
    origin: &str,
) -> anyhow::Result<()> {
    let mut messages = sub.messages().await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(message) = messages.next().await {
            let message = message?;
            let value: Value = serde_json::from_slice(&message.payload)?;
            message.ack().await.map_err(|e| anyhow::anyhow!("{e}"))?;
            if value["head"]["workflow:origin"] == origin {
                assert_eq!(value["kind"], kind, "{value}");
                return Ok(());
            }
        }
        anyhow::bail!("timer subscription closed")
    })
    .await?
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn settling_one_origins_promise_keeps_the_other_origins_real_timer() -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;
    let mut first = OriginState::new("first.origin/with:delimiters");
    let mut second = OriginState::new("second.origin/with:delimiters");
    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    let deadline = chrono::Utc::now().timestamp_millis() + 3_000;
    for state in [&mut first, &mut second] {
        request(
            state,
            "promise.create",
            json!({"id": "same.id/with:delimiters", "timeoutAt": deadline, "tags": {"workflow:timer": "true"}}),
        );
        publish(&js, state).await?;
    }
    request(
        &mut first,
        "promise.settle",
        json!({"id": "same.id/with:delimiters", "state": "resolved"}),
    );
    publish(&js, &mut first).await?;

    timeout_message(&sub, "promise.timeout", &second.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn halting_one_origins_task_keeps_the_other_origins_real_lease_timer() -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;
    let mut first = OriginState::new("first.origin/with:delimiters");
    let mut second = OriginState::new("second.origin/with:delimiters");
    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    for state in [&mut first, &mut second] {
        request(
            state,
            "task.create",
            json!({
                "pid": "worker", "ttl": 3_000,
                "action": {"kind": "promise.create", "data": {
                    "id": "same.id/with:delimiters", "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
                    "tags": {"workflow:target": "nats://worker"}
                }}
            }),
        );
        publish(&js, state).await?;
    }
    request(
        &mut first,
        "task.halt",
        json!({"id": "same.id/with:delimiters"}),
    );
    publish(&js, &mut first).await?;

    timeout_message(&sub, "task.timeout", &second.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn deleting_one_origins_schedule_keeps_the_other_origins_real_cron() -> anyhow::Result<()> {
    let (_container, _nc, js) = broker().await?;
    let mut first = OriginState::new("first.origin/with:delimiters");
    let mut second = OriginState::new("second.origin/with:delimiters");
    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    for state in [&mut first, &mut second] {
        request(
            state,
            "schedule.create",
            json!({
                "id": "same.id/with:delimiters", "cron": "* * * * * *", "promiseId": "run-{{.timestamp}}", "promiseTimeout": 60_000
            }),
        );
        publish(&js, state).await?;
    }
    request(
        &mut first,
        "schedule.delete",
        json!({"id": "same.id/with:delimiters"}),
    );
    publish(&js, &mut first).await?;

    timeout_message(&sub, "schedule.timeout", &second.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn recovery_rearms_an_idle_legacy_origin_from_its_stored_deadline() -> anyhow::Result<()> {
    let (_container, nc, js) = broker().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("legacy.origin/with:delimiters");
    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    request(
        &mut state,
        "promise.create",
        json!({"id": "same.id/with:delimiters", "timeoutAt": chrono::Utc::now().timestamp_millis() + 3_000, "tags": {"workflow:timer": "true"}}),
    );
    state.timeouts.clear();
    let mut encoded = serde_json::to_value(&state)?;
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&encoded)?.into(),
    )
    .await?;
    let clock = ServerClock::new();
    assert_eq!(
        durable_nats::recovery::origins_with_sendable_outbox(&kv, &clock).await,
        vec![state.origin.clone()]
    );
    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    let mut cache = HashMap::new();
    assert_eq!(
        flush_outbox(&io, &mut cache, &state.origin, &clock).await,
        OutboxStatus::Empty
    );
    cache.clear();
    assert_eq!(
        flush_outbox(&io, &mut cache, &state.origin, &clock).await,
        OutboxStatus::Empty
    );

    timeout_message(&sub, "promise.timeout", &state.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS direct-get and scheduler support"]
async fn recovery_reconciles_a_missing_scoped_timer_after_outbox_clear() -> anyhow::Result<()> {
    let (_container, nc, js) = broker().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("scoped.reconcile.origin");
    request(
        &mut state,
        "promise.create",
        json!({
            "id": "missing-timer",
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 500,
            "tags": {"workflow:timer": "true"}
        }),
    );
    publish(&js, &mut state).await?;
    let subject = durable_nats::stream::promise_timeout_subject(&state.origin, "missing-timer");
    let stream = js.get_stream(durable_nats::stream::STREAM_NAME).await?;
    stream.purge().filter(subject).await?;
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;

    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    let mut cache = HashMap::new();
    assert!(
        io.reconcile_timers(&mut cache, &state.origin, &ServerClock::new())
            .await?
    );
    assert_eq!(
        flush_outbox(&io, &mut cache, &state.origin, &ServerClock::new()).await,
        OutboxStatus::Empty
    );

    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    timeout_message(&sub, "promise.timeout", &state.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS direct-get and scheduler support"]
async fn recovery_accepts_matching_and_rejects_mismatched_timer_records() -> anyhow::Result<()> {
    let (_container, nc, js) = broker().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("scoped.match.origin");
    request(
        &mut state,
        "promise.create",
        json!({
            "id": "matching-timer",
            "timeoutAt": chrono::Utc::now().timestamp_millis() + 60_000,
            "tags": {"workflow:timer": "true"}
        }),
    );
    publish(&js, &mut state).await?;
    let subject = durable_nats::stream::promise_timeout_subject(&state.origin, "matching-timer");
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;

    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    let mut cache = HashMap::new();
    assert!(
        !io.reconcile_timers(&mut cache, &state.origin, &ServerClock::new())
            .await?
    );

    js.publish(subject, "mismatched".into()).await?.await?;
    cache.clear();
    assert!(io
        .reconcile_timers(&mut cache, &state.origin, &ServerClock::new())
        .await
        .is_err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS scheduler support"]
async fn recovery_delivers_an_overdue_legacy_deadline_without_request_traffic() -> anyhow::Result<()>
{
    let (_container, nc, js) = broker().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("overdue.legacy.origin");
    let sub = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    request(
        &mut state,
        "promise.create",
        json!({"id": "overdue", "timeoutAt": chrono::Utc::now().timestamp_millis() + 500, "tags": {"workflow:timer": "true"}}),
    );
    state.timeouts.clear();
    let mut encoded = serde_json::to_value(&state)?;
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&encoded)?.into(),
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    let mut cache = HashMap::new();
    assert_eq!(
        flush_outbox(&io, &mut cache, &state.origin, &ServerClock::new()).await,
        OutboxStatus::Empty
    );

    timeout_message(&sub, "promise.timeout", &state.origin).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker with NATS direct-get and scheduler support"]
async fn recovery_repairs_more_than_one_batch_of_missing_timers() -> anyhow::Result<()> {
    let (_container, nc, js) = broker().await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let mut state = OriginState::new("scoped.reconcile.batches");
    let deadline = chrono::Utc::now().timestamp_millis() + 120_000;
    for i in 0..65 {
        request(
            &mut state,
            "promise.create",
            json!({
                "id": format!("timer-{i}"), "timeoutAt": deadline,
                "tags": {"workflow:timer": "true"}
            }),
        );
    }
    assert_eq!(state.timeouts.len(), 65);
    state.timeouts.clear();
    kv.put(
        durable_nats::store::kv_key(&state.origin),
        serde_json::to_vec(&state)?.into(),
    )
    .await?;
    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    let mut cache = HashMap::new();
    let clock = ServerClock::new();
    for count in [64, 1] {
        assert!(
            io.reconcile_timers(&mut cache, &state.origin, &clock)
                .await?
        );
        let (saved, _) = durable_nats::store::load_state_at_key(
            &kv,
            &durable_nats::store::kv_key(&state.origin),
        )
        .await?
        .unwrap();
        assert_eq!(saved.timeouts.len(), count);
        assert_eq!(
            flush_outbox(&io, &mut cache, &state.origin, &clock).await,
            OutboxStatus::Empty
        );
    }
    assert!(
        !io.reconcile_timers(&mut cache, &state.origin, &clock)
            .await?
    );
    let stream = js.get_stream(durable_nats::stream::STREAM_NAME).await?;
    for i in 0..65 {
        let subject =
            durable_nats::stream::promise_timeout_subject(&state.origin, &format!("timer-{i}"));
        stream.direct_get_last_for_subject(subject).await?;
    }
    Ok(())
}
