use base64::Engine;
use durable_nats::state_blob::{BlobEntry, BlobKv};
use durable_nats::store::{kv_key, resolve_origin_key, StoreError};
use std::collections::HashMap;
use std::time::Duration;

use durable_nats::clock::ServerClock;
use durable_nats::recovery::origins_with_sendable_outbox;
use durable_nats::store::{load_state_direct, save_state_bounded, OriginState, PayloadLimit};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

struct Heads(HashMap<String, BlobEntry>);

impl BlobKv for Heads {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.0.get(key).cloned())
    }
    async fn create(&self, _: &str, _: Vec<u8>) -> Result<u64, StoreError> {
        panic!("key resolution must not mutate storage")
    }
    async fn update(&self, _: &str, _: Vec<u8>, _: u64) -> Result<u64, StoreError> {
        panic!("key resolution must not mutate storage")
    }
    async fn purge(&self, _: &str, _: u64) -> Result<(), StoreError> {
        panic!("key resolution must not mutate storage")
    }
}

#[tokio::test]
async fn long_origin_storage_preserves_legacy_authority_and_refuses_ambiguous_heads() {
    let origin = "o".repeat(4096);
    let legacy = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(origin.as_bytes());
    let canonical = kv_key(&origin);
    assert!(canonical.len() < 128);
    assert_ne!(canonical, kv_key(&format!("{}x", "o".repeat(4095))));
    assert_eq!(kv_key("ordinary"), "b3JkaW5hcnk");
    assert_eq!(
        resolve_origin_key(&Heads(HashMap::new()), &origin)
            .await
            .unwrap(),
        canonical
    );
    for deleted in [false, true] {
        let head = BlobEntry {
            value: Vec::new(),
            revision: 7,
            deleted,
        };
        let mut entries = HashMap::from([(legacy.clone(), head.clone())]);
        assert_eq!(
            resolve_origin_key(&Heads(entries.clone()), &origin)
                .await
                .unwrap(),
            legacy
        );
        entries.insert(canonical.clone(), head);
        assert!(resolve_origin_key(&Heads(entries), &origin).await.is_err());
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn legal_long_origins_persist_load_and_remain_discoverable_without_disconnects(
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
    let origin = "o".repeat(durable_nats::validate::ORIGIN_MAX_LEN);
    durable_nats::validate::validate_nats_request_head(&origin, "long-store", "v").unwrap();
    let mut state = OriginState::new(&origin);
    let mut encoded = serde_json::to_value(&state)?;
    encoded.as_object_mut().unwrap().remove("timeout_namespace");
    state = serde_json::from_value(encoded)?;
    let limit = PayloadLimit::from_max_payload(nc.server_info().max_payload);

    let saved = tokio::time::timeout(
        Duration::from_secs(5),
        save_state_bounded(&kv, &mut HashMap::new(), &origin, &state, 0, limit),
    )
    .await;

    assert!(
        matches!(saved, Ok(Ok(_))),
        "legal long origin must fit bounded storage subjects: {saved:?}"
    );
    let (loaded, revision) = load_state_direct(&kv, &origin).await?.unwrap();
    assert_eq!(loaded.origin, origin);
    assert!(revision > 0);
    let discovered =
        origins_with_sendable_outbox(&kv, &ServerClock::with_local_source(|| 1_000)).await;
    assert!(
        discovered.contains(&origin),
        "recovery must discover hashed origin storage"
    );
    assert_eq!(
        nc.connection_state(),
        async_nats::connection::State::Connected
    );
    Ok(())
}
