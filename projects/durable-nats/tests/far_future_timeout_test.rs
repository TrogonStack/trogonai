use std::time::Duration;

use durable_nats::protocol::{OutgoingTimeout, TimeoutSource, MAX_TIMESTAMP_MS};
use futures::StreamExt;
use serde_json::{json, value::RawValue, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

#[tokio::test]
#[ignore = "requires Docker"]
async fn a_year_9999_deadline_does_not_overflow_into_an_immediate_broker_delivery(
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
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let consumer = durable_nats::stream::subscribe(&js, &[0])
        .await?
        .pop()
        .unwrap();
    let target = durable_nats::stream::publish_subject("future-origin");
    let schedule = durable_nats::protocol::schedule_at(MAX_TIMESTAMP_MS);
    let payload = json!({"kind": "promise.timeout", "head": {"workflow:origin": "future-origin"}, "data": {"id": "root", "timeoutAt": MAX_TIMESTAMP_MS}});
    let outbox = OutgoingTimeout {
        source: TimeoutSource::Request,
        op: "publish".into(),
        subject: "workflow.timeouts.test.future".into(),
        schedule_at: schedule.clone(),
        target,
        headers: None,
        message: Some(RawValue::from_string(payload.to_string())?),
        lease: None,
    };
    let before = chrono::Utc::now();

    durable_nats::server::publish_timeouts(&js, std::slice::from_ref(&outbox)).await?;

    let mut messages = consumer.messages().await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(750), messages.next())
            .await
            .is_err(),
        "a far-future deadline fired immediately through the native scheduler"
    );
    let raw = js
        .get_stream(durable_nats::constants::STREAM_NAME)
        .await?
        .get_last_raw_message_by_subject(&outbox.subject)
        .await?;
    let stored_schedule = raw
        .headers
        .get("Nats-Schedule")
        .unwrap()
        .as_str()
        .strip_prefix("@at ")
        .unwrap();
    let checkpoint = chrono::DateTime::parse_from_rfc3339(stored_schedule)?;
    assert!(checkpoint.timestamp_nanos_opt().is_some());
    assert!(checkpoint > before);
    assert!(
        checkpoint.timestamp_millis()
            <= chrono::Utc::now().timestamp_millis() + durable_nats::protocol::MAX_TTL_MS
    );
    let retained: Value = serde_json::from_slice(&raw.payload)?;
    assert_eq!(retained["data"]["timeoutAt"], MAX_TIMESTAMP_MS);
    assert_eq!(outbox.schedule_at, schedule);
    assert_eq!(outbox.message.as_ref().unwrap().get(), payload.to_string());
    let mut state = durable_nats::store::OriginState::new("future-origin");
    let head = durable_nats::protocol::RequestHead {
        corr_id: "checkpoint-rearm".into(),
        version: durable_nats::protocol::VERSION.into(),
        origin: state.origin.clone(),
        debug_time: None,
    };
    let create = durable_nats::protocol::RawRequest {
        kind: "promise.create".into(),
        head: head.clone(),
        data: RawValue::from_string(
            json!({"id": "root", "timeoutAt": MAX_TIMESTAMP_MS}).to_string(),
        )?,
    };
    durable_nats::handler::dispatch(
        &mut state,
        &create,
        None,
        None,
        before.timestamp_millis(),
        false,
    );
    state.timeouts.clear();
    let early = durable_nats::protocol::RawRequest {
        kind: "promise.timeout".into(),
        head,
        data: RawValue::from_string(retained["data"].to_string())?,
    };
    durable_nats::handler::dispatch(
        &mut state,
        &early,
        None,
        None,
        checkpoint.timestamp_millis(),
        false,
    );
    assert_eq!(state.promises["root"].state, "pending");
    assert_eq!(state.promises["root"].timeout_at, MAX_TIMESTAMP_MS);
    assert_eq!(state.timeouts.len(), 1);
    assert_eq!(state.timeouts[0].schedule_at, schedule);
    Ok(())
}
