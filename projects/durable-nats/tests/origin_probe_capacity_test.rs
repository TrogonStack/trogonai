//! Uses Docker by default. Set `DURABLE_ORIGIN_PROBE_NATS_URL` to an owned
//! literal-loopback broker configured with the expected small `max_payload` to
//! run these capacity and legacy-authority cases without Docker.

use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use durable_nats::store::{load_state_direct, save_state_bounded, OriginState, PayloadLimit};
use serde_json::Value;
use testcontainers::{
    core::{IntoContainerPort, Mount, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

async fn broker_for_capacity(
    origin_len: usize,
) -> anyhow::Result<(
    Option<testcontainers::ContainerAsync<GenericImage>>,
    async_nats::Client,
)> {
    if let Ok(address) = std::env::var("DURABLE_ORIGIN_PROBE_NATS_URL") {
        anyhow::ensure!(
            address.starts_with("nats://127.0.0.1:") || address.starts_with("nats://[::1]:"),
            "origin capacity regression requires a literal-loopback broker"
        );
        return Ok((None, {
            let __nats_address = address;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?));
    }

    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_mount(Mount::bind_mount(
                format!(
                    "{}/tests/fixtures/nats-origin-{origin_len}-capacity.conf",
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
    Ok((Some(container), nc))
}

async fn an_exact_cap_origin_still_fits_its_authoritative_legacy_lookup(
    origin_len: usize,
    max_payload: usize,
) -> anyhow::Result<()> {
    let (container, nc) = broker_for_capacity(origin_len).await?;
    assert_eq!(nc.server_info().max_payload, max_payload);
    let js = async_nats::jetstream::new(nc.clone());
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let origin = "o".repeat(origin_len);
    durable_nats::validate::validate_nats_request_head(&origin, "origin-capacity", "v").unwrap();
    let state = OriginState::new(&origin);
    let mut old_state = serde_json::to_value(&state)?;
    old_state
        .as_object_mut()
        .unwrap()
        .remove("timeout_namespace");
    let limit = PayloadLimit::from_max_payload(max_payload);
    assert_eq!(serde_json::to_vec(&old_state)?.len(), limit.bytes());
    let healthy: Value = js.request("STREAM.INFO.KV_WORKFLOW_STATE", &()).await?;
    assert!(healthy.get("error").is_none(), "{healthy}");

    let saved = tokio::time::timeout(
        Duration::from_secs(5),
        save_state_bounded(&kv, &mut HashMap::new(), &origin, &state, 0, limit),
    )
    .await;

    let healthy: Value = tokio::time::timeout(
        Duration::from_secs(5),
        js.request("STREAM.INFO.KV_WORKFLOW_STATE", &()),
    )
    .await??;
    assert!(healthy.get("error").is_none(), "{healthy}");
    // Borrow the container: moving it here would remove the broker before the load below.
    if let Some(container) = &container {
        let logs = String::from_utf8(container.stderr_to_vec().await?)?;
        assert!(
            matches!(saved, Ok(Ok(_))),
            "accepted {origin_len}-byte origin at exact application cap must save with max_payload={max_payload}: {saved:?}; broker: {logs}"
        );
    } else {
        assert!(
            matches!(saved, Ok(Ok(_))),
            "accepted {origin_len}-byte origin at exact application cap must save with max_payload={max_payload}: {saved:?}"
        );
    }
    let (loaded, _) = tokio::time::timeout(Duration::from_secs(5), load_state_direct(&kv, &origin))
        .await??
        .expect("saved origin remains readable");
    assert_eq!(loaded.origin, origin);
    assert!(loaded.promises.is_empty());
    nc.flush().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn first_hashed_origin_at_exact_cap_fits_legacy_lookup_metadata() -> anyhow::Result<()> {
    an_exact_cap_origin_still_fits_its_authoritative_legacy_lookup(1025, 1392).await
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn maximum_origin_at_exact_cap_fits_legacy_lookup_metadata() -> anyhow::Result<()> {
    an_exact_cap_origin_still_fits_its_authoritative_legacy_lookup(4096, 4463).await
}

enum LegacyHead {
    Value,
    Tombstone,
    Ambiguous,
}

async fn an_existing_legacy_head_keeps_authority_at_the_small_payload_cap(
    layout: LegacyHead,
) -> anyhow::Result<()> {
    let (container, nc) = broker_for_capacity(1025).await?;
    assert_eq!(nc.server_info().max_payload, 1392);
    let js = async_nats::jetstream::new(nc.clone());
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let origin = "o".repeat(1025);
    let legacy_key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(origin.as_bytes());
    let bounded_key = durable_nats::store::kv_key(&origin);
    let mut old_state = serde_json::to_value(OriginState::new(&origin))?;
    old_state
        .as_object_mut()
        .unwrap()
        .remove("timeout_namespace");
    let encoded = serde_json::to_vec(&old_state)?;
    let limit = PayloadLimit::from_max_payload(1392);
    assert_eq!(encoded.len(), limit.bytes());
    kv.create(&legacy_key, encoded.clone().into()).await?;
    if matches!(layout, LegacyHead::Tombstone) {
        kv.delete(&legacy_key).await?;
    }
    if matches!(layout, LegacyHead::Ambiguous) {
        kv.create(&bounded_key, encoded.into()).await?;
    }
    let before = kv.entry(&legacy_key).await?.expect("seeded legacy head");

    let loaded =
        tokio::time::timeout(Duration::from_secs(5), load_state_direct(&kv, &origin)).await?;

    if matches!(layout, LegacyHead::Ambiguous) {
        let error = loaded.expect_err("two physical heads must reject");
        assert!(error.to_string().contains("ambiguous"), "{error}");
        let after = kv.entry(&legacy_key).await?.expect("legacy head retained");
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.value, before.value);
        assert_eq!(kv.entry(&bounded_key).await?.unwrap().value, before.value);
    } else {
        let (state, revision) = loaded?.expect("legacy authority retained");
        assert_eq!(state.origin, origin);
        assert_eq!(revision, before.revision);
        let saved = tokio::time::timeout(
            Duration::from_secs(5),
            save_state_bounded(&kv, &mut HashMap::new(), &origin, &state, revision, limit),
        )
        .await??;
        assert!(saved > revision);
        assert!(kv.entry(&bounded_key).await?.is_none());
        assert_eq!(kv.entry(&legacy_key).await?.unwrap().revision, saved);
        let (loaded, _) = load_state_direct(&kv, &origin).await?.unwrap();
        assert_eq!(loaded.origin, origin);
    }
    let healthy: Value = js.request("STREAM.INFO.KV_WORKFLOW_STATE", &()).await?;
    assert!(healthy.get("error").is_none(), "{healthy}");
    nc.flush().await?;
    if let Some(container) = container {
        let logs = String::from_utf8(container.stderr_to_vec().await?)?;
        assert!(!logs.contains("maximum payload exceeded"), "{logs}");
        assert!(!logs.contains("maximum control line exceeded"), "{logs}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn small_payload_lookup_preserves_an_existing_legacy_value() -> anyhow::Result<()> {
    an_existing_legacy_head_keeps_authority_at_the_small_payload_cap(LegacyHead::Value).await
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn small_payload_lookup_preserves_an_existing_legacy_tombstone() -> anyhow::Result<()> {
    an_existing_legacy_head_keeps_authority_at_the_small_payload_cap(LegacyHead::Tombstone).await
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn small_payload_lookup_rejects_both_physical_heads() -> anyhow::Result<()> {
    an_existing_legacy_head_keeps_authority_at_the_small_payload_cap(LegacyHead::Ambiguous).await
}
