use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine;
use durable_nats::state_blob::{load_origin, BlobEntry, BlobKv};
use durable_nats::store::{kv_key, resolve_origin_key, OriginState, PayloadLimit, StoreError};
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    runners::AsyncRunner,
    GenericImage, ImageExt,
};

#[derive(Default)]
struct Heads {
    values: Mutex<HashMap<String, BlobEntry>>,
    stale_direct_key: Option<String>,
}

impl Heads {
    fn head(&self, key: &str) -> Option<BlobEntry> {
        self.values.lock().unwrap().get(key).cloned()
    }
}

impl BlobKv for Heads {
    async fn authoritative_entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.head(key))
    }
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        if self.stale_direct_key.as_deref() == Some(key) {
            return Ok(None);
        }
        Ok(self.head(key))
    }

    async fn create(&self, _: &str, _: Vec<u8>) -> Result<u64, StoreError> {
        panic!("origin reads must not create storage")
    }
    async fn update(&self, _: &str, _: Vec<u8>, _: u64) -> Result<u64, StoreError> {
        panic!("origin reads must not update storage")
    }
    async fn purge(&self, _: &str, _: u64) -> Result<(), StoreError> {
        panic!("origin reads must not purge storage")
    }
}

#[tokio::test]
async fn legacy_body_origin_is_never_relabelled_to_the_requested_origin() {
    let owner = "requested-origin";
    let foreign = OriginState::new("foreign-origin");
    let encoded = serde_json::to_vec(&foreign).unwrap();
    let io = Heads {
        values: Mutex::new(HashMap::from([(
            kv_key(owner),
            BlobEntry {
                value: encoded.clone(),
                revision: 7,
                deleted: false,
            },
        )])),
        stale_direct_key: None,
    };

    assert!(load_origin(&io, owner, PayloadLimit::unbounded())
        .await
        .is_err());

    assert_eq!(io.head(&kv_key(owner)).unwrap().value, encoded);
}

#[tokio::test]
async fn stale_direct_absence_does_not_replace_an_existing_legacy_authority() {
    let owner = "o".repeat(1_025);
    let legacy = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(owner.as_bytes());
    let io = Heads {
        values: Mutex::new(HashMap::from([(
            legacy.clone(),
            BlobEntry {
                value: serde_json::to_vec(&OriginState::new(&owner)).unwrap(),
                revision: 7,
                deleted: false,
            },
        )])),
        stale_direct_key: Some(legacy.clone()),
    };
    assert!(io.entry(&legacy).await.unwrap().is_none());
    assert!(io.head(&legacy).is_some());

    assert_eq!(resolve_origin_key(&io, &owner).await.unwrap(), legacy);
}

async fn broker() -> anyhow::Result<(
    testcontainers::ContainerAsync<GenericImage>,
    async_nats::jetstream::kv::Store,
)> {
    let container = GenericImage::new("nats", "2.14.6")
        .with_exposed_port(4222.tcp())
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .start()
        .await?;
    let port = container.get_host_port_ipv4(4222).await?;
    let nc = async_nats::connect(format!("nats://127.0.0.1:{port}")).await?;
    let kv = durable_nats::stream::ensure_kv(&async_nats::jetstream::new(nc)).await?;
    Ok((container, kv))
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn physical_scans_do_not_relabel_foreign_legacy_body_origins() -> anyhow::Result<()> {
    let (_container, kv) = broker().await?;
    let foreign = serde_json::to_vec(&OriginState::new("foreign-origin"))?;
    let key = kv_key("requested-origin");
    kv.put(&key, foreign.clone().into()).await?;

    assert!(durable_nats::store::load_state_at_key(&kv, &key)
        .await
        .is_err());

    assert_eq!(kv.get(&key).await?.unwrap().as_ref(), foreign);
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn ambiguous_heads_are_quarantined_by_physical_scans_and_debug() -> anyhow::Result<()> {
    let (_container, kv) = broker().await?;
    let owner = "o".repeat(1_025);
    let legacy = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(owner.as_bytes());
    let canonical = kv_key(&owner);
    for (key, promise) in [(&legacy, "legacy"), (&canonical, "canonical")] {
        let mut state = OriginState::new(&owner);
        let req: durable_nats::protocol::RawRequest = serde_json::from_value(json!({
            "kind": "promise.create", "data": {"id": promise, "timeoutAt": 60_000}
        }))?;
        durable_nats::handler::dispatch(&mut state, &req, None, None, 1_000, false);
        let mut encoded = serde_json::to_value(state)?;
        encoded.as_object_mut().unwrap().remove("timeout_namespace");
        kv.put(key, serde_json::to_vec(&encoded)?.into()).await?;
    }
    let before_legacy = kv.entry(&legacy).await?.unwrap();
    let before_canonical = kv.entry(&canonical).await?.unwrap();
    let physical_legacy = durable_nats::store::load_state_at_key(&kv, &legacy).await;
    let physical_canonical = durable_nats::store::load_state_at_key(&kv, &canonical).await;
    let discovered = durable_nats::recovery::origins_with_sendable_outbox(
        &kv,
        &durable_nats::clock::ServerClock::with_local_source(|| 1_000),
    )
    .await;
    let head = durable_nats::protocol::RequestHead {
        corr_id: "authority".into(),
        version: durable_nats::protocol::VERSION.into(),
        origin: owner,
        debug_time: None,
    };
    let snap: Value =
        serde_json::from_slice(&durable_nats::debug::handle_debug_snap(&kv, &head).await)?;
    let tick: Value = serde_json::from_slice(
        &durable_nats::debug::handle_debug_tick(
            &kv,
            &head,
            &durable_nats::protocol::DebugTickData { time: 0 },
        )
        .await,
    )?;

    assert!(physical_legacy.is_err());
    assert!(physical_canonical.is_err());
    assert!(discovered.is_empty());
    assert_eq!(snap["data"]["promises"], json!([]));
    assert_eq!(tick["head"]["status"], 500);
    let after_legacy = kv.entry(&legacy).await?.unwrap();
    let after_canonical = kv.entry(&canonical).await?.unwrap();
    assert_eq!(before_legacy.revision, after_legacy.revision);
    assert_eq!(before_legacy.value, after_legacy.value);
    assert_eq!(before_canonical.revision, after_canonical.revision);
    assert_eq!(before_canonical.value, after_canonical.value);
    Ok(())
}
