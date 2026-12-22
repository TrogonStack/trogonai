use std::collections::HashMap;

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{flush_outbox, NatsIo, OutboxStatus};
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::state_blob::{self, BlobKv, NatsBlobKv};
use durable_nats::store::{self, OriginState, PayloadLimit};
use serde_json::value::RawValue;
use testcontainers::{
    core::{IntoContainerPort, Mount, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn real_broker_recovers_exact_cap_legacy_state_and_debug_reads_its_manifest(
) -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_mount(Mount::bind_mount(
                format!(
                    "{}/tests/fixtures/nats-small.conf",
                    env!("CARGO_MANIFEST_DIR")
                ),
                "/nats.conf",
            ))
            .with_cmd(["-c", "/nats.conf"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let origin = "live-cap";
    let mut state = OriginState::new(origin);
    let request = RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead { corr_id: "capacity".to_owned(), version: VERSION.to_owned(), origin: origin.to_owned(), debug_time: None },
        data: RawValue::from_string(serde_json::json!({"id": "timer", "timeoutAt": 999_999_999_999i64, "param": {}, "tags": {}}).to_string())?,
    };
    durable_nats::handler::dispatch(&mut state, &request, None, None, 1_000, false);
    state.timeouts.clear();
    state.promises.get_mut("timer").unwrap().param.headers =
        Some(HashMap::from([("padding".to_owned(), String::new())]));
    let mut legacy = serde_json::to_value(&state)?;
    legacy.as_object_mut().unwrap().remove("timeout_namespace");
    let limit = PayloadLimit::from_max_payload(nc.server_info().max_payload);
    let padding = limit.bytes() - serde_json::to_vec(&legacy)?.len();
    legacy["promises"]["timer"]["param"]["headers"]["padding"] = "x".repeat(padding).into();
    let encoded = serde_json::to_vec(&legacy)?;
    assert_eq!(encoded.len(), limit.bytes());
    kv.create(store::kv_key(origin), encoded.into()).await?;
    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    assert_eq!(
        flush_outbox(
            &io,
            &mut HashMap::new(),
            origin,
            &ServerClock::with_local_source(|| 1_000)
        )
        .await,
        OutboxStatus::Empty
    );
    let root = kv.entry(store::kv_key(origin)).await?.unwrap();
    assert!(state_blob::parse_manifest(&root.value)?.is_some());
    let (loaded, _) = store::load_state_direct(&kv, origin).await?.unwrap();
    assert_eq!(serde_json::to_value(&loaded.promises)?, legacy["promises"]);
    let snapshot: serde_json::Value =
        serde_json::from_slice(&durable_nats::debug::handle_debug_snap(&kv, &request.head).await)?;
    assert_eq!(snapshot["head"]["status"], 200);
    assert_eq!(snapshot["data"]["promises"][0]["id"], "timer");
    let adapter = NatsBlobKv { kv: &kv };
    assert!(adapter.entry(&store::kv_key(origin)).await?.is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn real_broker_migrates_a_large_origin_without_receipt_headroom() -> anyhow::Result<()> {
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_mount(Mount::bind_mount(
                format!(
                    "{}/tests/fixtures/nats-receipt-capacity.conf",
                    env!("CARGO_MANIFEST_DIR")
                ),
                "/nats.conf",
            ))
            .with_cmd(["-c", "/nats.conf"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let js = async_nats::jetstream::new(nc.clone());
    durable_nats::stream::ensure_stream(&js, 1).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let origin = "r".repeat(1024);
    let mut legacy = serde_json::to_value(OriginState::new(&origin))?;
    legacy.as_object_mut().unwrap().remove("timeout_namespace");
    let bytes = serde_json::to_vec(&legacy)?;
    let limit = PayloadLimit::from_max_payload(nc.server_info().max_payload);
    assert_eq!(bytes.len(), limit.bytes());
    kv.create(store::kv_key(&origin), bytes.into()).await?;
    let io = NatsIo {
        nc: &nc,
        js: &js,
        kv: &kv,
    };
    assert_eq!(
        flush_outbox(
            &io,
            &mut HashMap::new(),
            &origin,
            &ServerClock::with_local_source(|| 1_000)
        )
        .await,
        OutboxStatus::Empty
    );
    let (loaded, _) = store::load_state_direct(&kv, &origin).await?.unwrap();
    assert_eq!(loaded.origin, origin);
    assert!(loaded.promises.is_empty());
    let root = kv.entry(store::kv_key(&origin)).await?.unwrap();
    assert!(state_blob::parse_manifest(&root.value)?.is_some());
    Ok(())
}
