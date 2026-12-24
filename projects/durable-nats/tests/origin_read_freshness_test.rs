use std::collections::HashMap;
use std::sync::Mutex;

use durable_nats::protocol::Value;
use durable_nats::state_blob::{
    check_state_budget, chunk_key, encode_manifest, load_origin, BlobEntry, BlobKv, BlobManifest,
};
use durable_nats::store::{kv_key, OriginState, PayloadLimit, StoreError, StoredPromise};
use sha2::{Digest, Sha256};

const ORIGIN: &str = "ordinary-origin";

struct LaggingReplica {
    committed: Mutex<HashMap<String, BlobEntry>>,
    direct: HashMap<String, BlobEntry>,
    replacement_after_chunk: Mutex<Option<BlobEntry>>,
    unavailable: Mutex<Option<(String, usize)>>,
    limit: PayloadLimit,
}

impl LaggingReplica {
    fn read(&self, key: &str, authoritative: bool) -> Option<BlobEntry> {
        let entry = if authoritative {
            self.committed.lock().unwrap().get(key).cloned()
        } else {
            self.direct.get(key).cloned()
        };
        if key.starts_with("blob.chunk.") {
            if let Some(replacement) = self.replacement_after_chunk.lock().unwrap().take() {
                self.committed
                    .lock()
                    .unwrap()
                    .insert(kv_key(ORIGIN), replacement);
            }
        }
        entry
    }
}

impl BlobKv for LaggingReplica {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.read(key, false))
    }

    async fn authoritative_entry_bounded(
        &self,
        key: &str,
        limit: PayloadLimit,
    ) -> Result<Option<BlobEntry>, StoreError> {
        assert_eq!(
            limit, self.limit,
            "reads must retain the broker request cap"
        );
        if let Some((failed_key, remaining)) = self.unavailable.lock().unwrap().as_mut() {
            if failed_key == key {
                if *remaining == 0 {
                    return Err(StoreError::Kv("authority unavailable".into()));
                }
                *remaining -= 1;
            }
        }
        Ok(self.read(key, true))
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

fn state_with_promise(id: &str) -> OriginState {
    let mut state = OriginState::new(ORIGIN);
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: "resolved".into(),
            param: Value::default(),
            value: Value::default(),
            tags: HashMap::new(),
            timeout_at: 60_000,
            created_at: 1_000,
            settled_at: Some(2_000),
            settlement_seq: None,
        },
    );
    state
}

fn json_entry(state: &OriginState, revision: u64) -> BlobEntry {
    BlobEntry {
        value: serde_json::to_vec(state).unwrap(),
        revision,
        deleted: false,
    }
}

fn json_replica(direct: Option<BlobEntry>) -> LaggingReplica {
    LaggingReplica {
        committed: Mutex::new(HashMap::from([(
            kv_key(ORIGIN),
            json_entry(&state_with_promise("committed"), 9),
        )])),
        direct: direct
            .map(|entry| HashMap::from([(kv_key(ORIGIN), entry)]))
            .unwrap_or_default(),
        replacement_after_chunk: Mutex::new(None),
        unavailable: Mutex::new(None),
        limit: PayloadLimit::from_max_payload(4_096),
    }
}

#[tokio::test]
async fn committed_short_origin_is_not_absent_when_a_direct_replica_lags() {
    let io = json_replica(None);
    assert!(io.entry(&kv_key(ORIGIN)).await.unwrap().is_none());
    let loaded = load_origin(&io, ORIGIN, io.limit).await.unwrap();
    let (state, revision) = loaded.expect("acknowledged origin must remain readable");
    assert_eq!(revision, 9);
    assert!(state.promises.contains_key("committed"));
}

#[tokio::test]
async fn committed_json_revision_replaces_an_old_direct_replica_value() {
    let io = json_replica(Some(json_entry(&state_with_promise("obsolete"), 3)));
    let (state, revision) = load_origin(&io, ORIGIN, io.limit).await.unwrap().unwrap();
    assert_eq!(revision, 9, "a fresh read must use the committed revision");
    assert!(state.promises.contains_key("committed"));
    assert!(!state.promises.contains_key("obsolete"));
}

fn blob_replica() -> LaggingReplica {
    let limit = PayloadLimit::from_max_payload(1_024);
    let mut state = state_with_promise("committed");
    state.timeout_namespace = serde_json::from_value(serde_json::json!({
        "legacy": {"after": {"kind": "promise", "id": "x".repeat(1_024)}}
    }))
    .unwrap();
    check_state_budget(&state, limit).unwrap();
    let encoded = serde_json::to_vec(&state).unwrap();
    assert!(encoded.len() > limit.bytes());
    let generation = format!("{:032x}", 1);
    let chunks = encoded.chunks(limit.bytes()).collect::<Vec<_>>();
    let mut committed = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            (
                chunk_key(&generation, index as u32),
                BlobEntry {
                    value: chunk.to_vec(),
                    revision: index as u64 + 1,
                    deleted: false,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    committed.insert(
        kv_key(ORIGIN),
        BlobEntry {
            value: encode_manifest(&BlobManifest {
                generation,
                length: encoded.len(),
                chunks: chunks.len() as u32,
                digest: format!("{:x}", Sha256::digest(&encoded)),
            })
            .unwrap(),
            revision: 9,
            deleted: false,
        },
    );
    LaggingReplica {
        direct: committed.clone(),
        committed: Mutex::new(committed),
        replacement_after_chunk: Mutex::new(None),
        unavailable: Mutex::new(None),
        limit,
    }
}

#[tokio::test]
async fn authority_loss_at_each_blob_read_never_falls_back_to_a_direct_value() {
    let root = kv_key(ORIGIN);
    let chunk = chunk_key(&format!("{:032x}", 1), 0);
    // The second root read validates the manifest after fetching its chunks.
    for fault in [(root.clone(), 0), (chunk, 0), (root, 1)] {
        for missing in [false, true] {
            let mut io = blob_replica();
            if missing {
                io.direct.clear();
            }
            *io.unavailable.lock().unwrap() = Some(fault.clone());
            let result = load_origin(&io, ORIGIN, io.limit).await;
            assert!(
                matches!(result, Err(StoreError::Kv(ref error)) if error == "authority unavailable")
            );
            *io.unavailable.lock().unwrap() = None;
            let (state, revision) = load_origin(&io, ORIGIN, io.limit).await.unwrap().unwrap();
            assert_eq!(revision, 9);
            assert!(state.promises.contains_key("committed"));
        }
    }
}

#[tokio::test]
async fn valid_blob_remains_readable_when_direct_chunks_are_missing() {
    let mut io = blob_replica();
    io.direct.retain(|key, _| !key.starts_with("blob.chunk."));
    let loaded = load_origin(&io, ORIGIN, io.limit).await;
    assert!(
        loaded.is_ok(),
        "committed chunks must be readable: {loaded:?}"
    );
    let (state, revision) = loaded.unwrap().unwrap();
    assert_eq!(revision, 9);
    assert!(state.promises.contains_key("committed"));
}

#[tokio::test]
async fn valid_blob_is_not_corrupt_when_direct_chunks_lag() {
    let mut io = blob_replica();
    for (key, entry) in &mut io.direct {
        if key.starts_with("blob.chunk.") {
            entry.value.fill(b'x');
        }
    }
    let loaded = load_origin(&io, ORIGIN, io.limit).await;
    assert!(
        loaded.is_ok(),
        "fresh chunks must determine integrity: {loaded:?}"
    );
    assert!(loaded
        .unwrap()
        .unwrap()
        .0
        .promises
        .contains_key("committed"));
}

#[tokio::test]
async fn blob_root_revalidation_observes_a_committed_replacement() {
    let io = blob_replica();
    *io.replacement_after_chunk.lock().unwrap() =
        Some(json_entry(&state_with_promise("replacement"), 10));
    let (state, revision) = load_origin(&io, ORIGIN, io.limit).await.unwrap().unwrap();
    assert_eq!(revision, 10, "revalidation must not use a lagging root");
    assert!(state.promises.contains_key("replacement"));
    assert!(!state.promises.contains_key("committed"));
}

#[tokio::test]
async fn retained_timeout_wins_over_a_pending_or_missing_direct_read() {
    let mut state = state_with_promise("p");
    let promise = state.promises.get_mut("p").unwrap();
    promise.state = "pending".into();
    promise.settled_at = None;
    let pending = json_entry(&state, 7);
    durable_nats::promises::apply_timeouts(&mut state, 60_000);
    let terminal = json_entry(&state, 9);
    for direct in [Some(pending), None] {
        let io = json_replica(direct);
        io.committed
            .lock()
            .unwrap()
            .insert(kv_key(ORIGIN), terminal.clone());
        let (fresh, revision) = load_origin(&io, ORIGIN, io.limit).await.unwrap().unwrap();
        assert_eq!(revision, 9);
        let p = &fresh.promises["p"];
        assert_eq!(p.state, "rejected_timedout");
        assert_eq!(p.settled_at, Some(60_000));
        assert_eq!(p.settlement_seq, Some(1));
    }
}
