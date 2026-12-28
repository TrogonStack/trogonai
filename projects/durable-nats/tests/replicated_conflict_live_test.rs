//! A replicated stream refuses a stale revision with error 10164 while another
//! write to the same key is in flight. A responder in front of a real broker
//! gives that refusal on demand, because a live cluster only gives it in a race.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_nats::jetstream::kv;
use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{execute_request, ExecuteError, ExecuteOptions, MAX_CAS_RETRIES};
use durable_nats::protocol::{RawRequest, RequestHead, TASK_RETRY_TTL, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{self, StoreError};
use futures::StreamExt;
use serde_json::value::RawValue;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    ContainerAsync, GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

const ORIGIN: &str = "replicated";
const PROXY: &str = "proxied.";
const WRITE_IN_FLIGHT: u64 = 10164;
const STREAM_OFFLINE: u64 = 10118;

struct Broker {
    _container: ContainerAsync<GenericImage>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    /// Writes go through the responder. Reads go straight to the stream.
    kv: kv::Store,
    writes: Arc<AtomicUsize>,
}

/// Starts a broker whose KV writes are refused with `code` whenever `refuse`
/// returns true for the write's zero-based position.
async fn broker(code: u64, refuse: fn(usize) -> bool) -> anyhow::Result<Broker> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc =
        trogon_nats::test_support::connect_nats_when_ready!(format!("nats://127.0.0.1:{port}"))?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let mut kv = durable_nats::stream::ensure_kv(&js).await?;

    let writes = Arc::new(AtomicUsize::new(0));
    let mut requests = nc.subscribe(format!("{PROXY}>")).await?;
    nc.flush().await?;
    let (client, stored, seen) = (nc.clone(), kv.prefix.clone(), writes.clone());
    tokio::spawn(async move {
        while let Some(request) = requests.next().await {
            let reply = request
                .reply
                .expect("a KV write expects an acknowledgement");
            if refuse(seen.fetch_add(1, Ordering::SeqCst)) {
                let refusal = serde_json::json!({
                    "error": { "code": 400, "err_code": code, "description": "refused" }
                });
                client
                    .publish(reply, refusal.to_string().into())
                    .await
                    .unwrap();
                continue;
            }
            let key = request.subject.strip_prefix(PROXY).unwrap();
            client
                .publish_with_reply_and_headers(
                    format!("{stored}{key}"),
                    reply,
                    request.headers.unwrap_or_default(),
                    request.payload,
                )
                .await
                .unwrap();
        }
    });
    kv.put_prefix = Some(PROXY.to_owned());
    Ok(Broker {
        _container: container,
        nc,
        js,
        kv,
        writes,
    })
}

async fn create_child(
    broker: &Broker,
    recovery: &OutboxRecovery,
) -> Result<Option<Vec<u8>>, ExecuteError> {
    let request = RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead {
            corr_id: "create".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(
            serde_json::json!({
                "id": "child",
                "timeoutAt": 999_999_999_999i64,
                "param": {},
                "tags": { "workflow:target": "nats://workers.branches" },
            })
            .to_string(),
        )
        .unwrap(),
    };
    execute_request(
        &broker.nc,
        &broker.js,
        &broker.kv,
        &mut HashMap::new(),
        ORIGIN,
        &request,
        ExecuteOptions {
            now: 1_000,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: TASK_RETRY_TTL,
            clock: &ServerClock::with_local_source(|| 1_000),
            recovery,
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_write_in_flight_delays_the_save_and_the_outbox_clear() -> anyhow::Result<()> {
    let broker = broker(WRITE_IN_FLIGHT, |write| write % 2 == 0).await?;
    let recovery = OutboxRecovery::new();
    let mut offers = broker.nc.subscribe("workers.branches").await?;
    broker.nc.flush().await?;

    let outcome = create_child(&broker, &recovery).await;

    let Ok(Some(reply)) = outcome else {
        panic!("the save should have been retried: {outcome:?}");
    };
    let reply: serde_json::Value = serde_json::from_slice(&reply)?;
    assert_eq!(reply["head"]["status"], 200);
    assert!(offers.next().await.is_some());
    let (state, _) = store::load_state_direct(&broker.kv, ORIGIN).await?.unwrap();
    assert!(state.promises.contains_key("child"));
    assert!(state.messages.is_empty() && state.timeouts.is_empty());
    assert!(!recovery.is_scheduled(ORIGIN));
    assert_eq!(broker.writes.load(Ordering::SeqCst), 4);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_write_that_stays_in_flight_exhausts_the_retry_budget() -> anyhow::Result<()> {
    let broker = broker(WRITE_IN_FLIGHT, |_| true).await?;

    let outcome = create_child(&broker, &OutboxRecovery::new()).await;

    assert!(
        matches!(outcome, Err(ExecuteError::CasExhausted)),
        "{outcome:?}"
    );
    assert_eq!(broker.writes.load(Ordering::SeqCst), MAX_CAS_RETRIES);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn another_refusal_is_not_retried_as_a_conflict() -> anyhow::Result<()> {
    let broker = broker(STREAM_OFFLINE, |_| true).await?;

    let outcome = create_child(&broker, &OutboxRecovery::new()).await;

    assert!(
        matches!(outcome, Err(ExecuteError::Save(StoreError::Kv(_)))),
        "{outcome:?}"
    );
    assert_eq!(broker.writes.load(Ordering::SeqCst), 1);
    Ok(())
}
