use std::collections::HashMap;
use std::sync::Mutex;

use base64::Engine;
use durable_nats::state_blob::{load_origin, BlobEntry, BlobKv};
use durable_nats::store::{kv_key, resolve_origin_key, OriginState, PayloadLimit, StoreError};
use serde_json::{json, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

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

#[cfg(unix)]
#[tokio::test]
#[ignore = "requires Docker"]
async fn wasm_capture_leaves_overdue_timers_and_queued_deliveries_untouched() -> anyhow::Result<()>
{
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use futures::StreamExt;

    let (container, kv) = broker().await?;
    let port = published_port(&container, 4222).await;
    let address = format!("nats://127.0.0.1:{port}");
    let client = {
        let __nats_address = &address;
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    let mut deliveries = client.subscribe("workers.wasm").await?;
    let mut requests = client.subscribe("workflow.requests.>").await?;
    client.flush().await?;

    let mut state = OriginState::new("capture");
    for (id, tags, timeout) in [
        (
            "run",
            json!({
                "workflow:fn": "workflow",
                "workflow:target": "nats://workers.wasm",
                "workflow:module": format!("sha256:{}", "a".repeat(64)),
            }),
            i64::MAX,
        ),
        (
            "run/0",
            json!({
                "workflow:timer": "true",
                "workflow:branch": "run",
                "workflow:parent": "run",
            }),
            1,
        ),
    ] {
        state.promises.insert(
            id.into(),
            serde_json::from_value(json!({
                "id": id, "state": "pending", "createdAt": 0, "timeoutAt": timeout,
                "tags": tags, "param": if id == "run" { json!({"data":"WzBd"}) } else { json!({}) },
                "value": {}
            }))?,
        );
    }
    state.messages.push(serde_json::from_value(json!({
        "address":"nats://workers.wasm", "key":"execution", "message":{"kind":"execute"}
    }))?);
    let key = kv_key(&state.origin);
    let before = serde_json::to_vec(&state)?;
    let revision = kv.put(&key, before.clone().into()).await?;
    let path =
        std::env::temp_dir().join(format!("wasm-capture-{:016x}.json", rand::random::<u64>()));
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_durable-nats"));
    command
        .args([
            "wasm-capture",
            "--nats-url",
            &address,
            "--origin",
            "capture",
            "--run",
            "run",
            "--output",
        ])
        .arg(&path);
    let output = command.output().await?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert_eq!(std::fs::metadata(&path)?.permissions().mode() & 0o077, 0);
    let captured: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert!(!command.output().await?.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&path)?)?,
        captured
    );
    std::fs::remove_file(path)?;

    assert_eq!(captured["revision"], revision);
    assert_eq!(captured["children"][0]["state"], "pending");
    assert_eq!(captured["children"][0]["timeoutAt"], 1);
    assert!(captured.get("messages").is_none());
    let after = kv.entry(&key).await?.unwrap();
    assert_eq!(after.revision, revision);
    assert_eq!(after.value.as_ref(), before);
    assert!(tokio::time::timeout(Duration::from_millis(250), async {
        tokio::select! {
            _ = requests.next() => (),
            _ = deliveries.next() => (),
        }
    })
    .await
    .is_err());
    Ok(())
}
