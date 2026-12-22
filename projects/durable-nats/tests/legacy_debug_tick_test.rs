use std::time::Duration;

use base64::Engine;
use durable_nats::protocol::{DebugTickData, RequestHead, VERSION};
use durable_nats::state_blob::{BlobKv, NatsBlobKv};
use durable_nats::store::{load_state_direct, OriginState};
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

#[tokio::test]
#[ignore = "requires Docker"]
async fn corrupt_long_legacy_origin_tick_fails_without_disconnecting_or_writing(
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
    let js = async_nats::jetstream::new(nc.clone());
    let kv = durable_nats::stream::ensure_kv(&js).await?;
    let stream_name = format!("KV_{}", durable_nats::constants::KV_BUCKET);
    let info_subject = format!("STREAM.INFO.{stream_name}");
    let info: Value = js.request(info_subject.clone(), &()).await?;
    assert!(info.get("error").is_none(), "{info}");
    let original_config = info["config"].clone();
    let origin = "o".repeat(durable_nats::validate::ORIGIN_MAX_LEN);
    let legacy_key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(origin.as_bytes());
    let mut seed_config = original_config.clone();
    let seed_subject = "legacy.debug.seed";
    seed_config["subjects"]
        .as_array_mut()
        .unwrap()
        .push(seed_subject.into());
    seed_config["subject_transform"] = json!({
        "src": seed_subject,
        "dest": format!("{}{legacy_key}", kv.prefix),
    });
    let update_subject = format!("STREAM.UPDATE.{stream_name}");
    let updated: Value = js.request(update_subject.clone(), &seed_config).await?;
    assert!(updated.get("error").is_none(), "{updated}");

    let valid_state = OriginState::new(&origin);
    js.publish(seed_subject, serde_json::to_vec(&valid_state)?.into())
        .await?
        .await?;
    let (loaded, _) = tokio::time::timeout(Duration::from_secs(5), load_state_direct(&kv, &origin))
        .await??
        .expect("transformed legacy origin must be readable");
    assert_eq!(loaded.origin, origin);
    js.publish(seed_subject, b"{".to_vec().into())
        .await?
        .await?;
    let restored: Value = js.request(update_subject, &original_config).await?;
    assert!(restored.get("error").is_none(), "{restored}");
    let io = NatsBlobKv { kv: &kv };
    let before = io.entry(&legacy_key).await?.expect("corrupt legacy head");
    assert_eq!(before.value, b"{");
    let healthy: Value = js.request(info_subject.clone(), &()).await?;
    assert!(healthy.get("error").is_none(), "{healthy}");

    let tick = tokio::time::timeout(
        Duration::from_secs(5),
        durable_nats::debug::handle_debug_tick(
            &kv,
            &RequestHead {
                corr_id: "legacy-corrupt-tick".into(),
                version: VERSION.into(),
                origin: origin.clone(),
                debug_time: None,
            },
            &DebugTickData { time: 0 },
        ),
    )
    .await;
    let logs = String::from_utf8(container.stderr_to_vec().await?)?;
    assert!(
        tick.is_ok(),
        "corrupt legacy tick must return a bounded error: {logs}"
    );
    let response: Value = serde_json::from_slice(&tick.unwrap())?;
    assert_eq!(response["head"]["status"], 500, "{response}");
    assert!(
        response["data"]
            .as_str()
            .unwrap_or_default()
            .contains("EOF"),
        "{response}"
    );
    assert!(!logs.contains("maximum control line exceeded"), "{logs}");
    let healthy: Value =
        tokio::time::timeout(Duration::from_secs(5), js.request(info_subject, &())).await??;
    assert!(healthy.get("error").is_none(), "{healthy}");
    nc.flush().await?;
    let after = io
        .entry(&legacy_key)
        .await?
        .expect("original corrupt head retained");
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.value, before.value);
    Ok(())
}
