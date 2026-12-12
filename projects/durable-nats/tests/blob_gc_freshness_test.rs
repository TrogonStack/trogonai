use std::collections::BTreeMap;
use std::sync::Mutex;

use durable_nats::blob_gc::{reclaim, reclaim_bounded, Reclaim};
use durable_nats::state_blob::{
    chunk_key, encode_manifest, encode_receipt, receipt_key, BlobEntry, BlobKv, BlobManifest,
    GenerationReceipt, ReceiptPhase,
};
use durable_nats::store::{kv_key, OriginState, PayloadLimit, StoreError};

#[derive(Default)]
struct LaggingReplica {
    committed: Mutex<BTreeMap<String, BlobEntry>>,
    direct_overrides: BTreeMap<String, Option<BlobEntry>>,
    purged: Mutex<Vec<String>>,
    limit: Option<PayloadLimit>,
}

impl LaggingReplica {
    fn actual(&self, key: &str) -> Option<BlobEntry> {
        self.committed.lock().unwrap().get(key).cloned()
    }

    fn put(&self, key: &str, value: Vec<u8>, revision: u64) {
        self.committed.lock().unwrap().insert(
            key.to_owned(),
            BlobEntry {
                value,
                revision,
                deleted: false,
            },
        );
    }
}

impl BlobKv for LaggingReplica {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self
            .direct_overrides
            .get(key)
            .cloned()
            .unwrap_or_else(|| self.actual(key)))
    }

    async fn authoritative_entry_bounded(
        &self,
        key: &str,
        limit: PayloadLimit,
    ) -> Result<Option<BlobEntry>, StoreError> {
        assert_eq!(limit, self.limit.unwrap_or(PayloadLimit::unbounded()));
        Ok(self.actual(key))
    }

    async fn create(&self, _: &str, _: Vec<u8>) -> Result<u64, StoreError> {
        panic!("the newer root already fences the candidate generation")
    }

    async fn update(&self, _: &str, _: Vec<u8>, _: u64) -> Result<u64, StoreError> {
        panic!("the newer root already fences the candidate generation")
    }

    async fn purge(&self, key: &str, revision: u64) -> Result<(), StoreError> {
        let mut entries = self.committed.lock().unwrap();
        if entries
            .get(key)
            .is_some_and(|entry| entry.revision <= revision)
        {
            entries.remove(key);
            self.purged.lock().unwrap().push(key.to_owned());
        }
        Ok(())
    }
}

fn candidate(io: &LaggingReplica) -> GenerationReceipt {
    let receipt = GenerationReceipt {
        origin: "origin".into(),
        root_key: kv_key("origin"),
        expected_revision: 1,
        generation: format!("{:032x}", 1),
        chunks: 2,
        created_at: 1_000,
        phase: ReceiptPhase::Sealed,
    };
    io.put(
        &receipt.root_key,
        serde_json::to_vec(&OriginState::new("origin")).unwrap(),
        10,
    );
    io.put(
        &receipt_key(&receipt.generation),
        encode_receipt(&receipt).unwrap(),
        2,
    );
    io.put(&chunk_key(&receipt.generation, 0), vec![1], 3);
    io.put(&chunk_key(&receipt.generation, 1), vec![2], 4);
    receipt
}

#[tokio::test]
async fn a_sealed_receipt_is_not_retired_over_a_chunk_hidden_by_a_lagging_replica() {
    let mut io = LaggingReplica::default();
    let receipt = candidate(&io);
    let key = receipt_key(&receipt.generation);
    let hidden_chunk = chunk_key(&receipt.generation, 0);
    io.direct_overrides.insert(hidden_chunk.clone(), None);
    assert!(io.entry(&hidden_chunk).await.unwrap().is_none());
    assert!(io.actual(&hidden_chunk).is_some());

    assert_eq!(reclaim(&io, &key, 100_000).await.unwrap(), Reclaim::Retired);

    assert!(
        io.actual(&hidden_chunk).is_none(),
        "retirement must not leave a committed chunk untracked"
    );
    assert!(io.actual(&chunk_key(&receipt.generation, 1)).is_none());
    assert!(io.actual(&key).is_none());
    assert_eq!(io.purged.lock().unwrap().last(), Some(&key));
}

#[tokio::test]
async fn bounded_cleanup_keeps_the_actual_request_cap_for_all_custody_reads() {
    let limit = PayloadLimit::from_max_payload(1_392);
    let mut io = LaggingReplica {
        limit: Some(limit),
        ..Default::default()
    };
    let receipt = candidate(&io);
    let key = receipt_key(&receipt.generation);
    let hidden_chunk = chunk_key(&receipt.generation, 0);
    io.direct_overrides.insert(hidden_chunk.clone(), None);

    assert_eq!(
        reclaim_bounded(&io, &key, 100_000, limit).await.unwrap(),
        Reclaim::Retired
    );

    assert!(io.actual(&hidden_chunk).is_none());
    assert!(io.actual(&key).is_none());
    assert_eq!(io.purged.lock().unwrap().last(), Some(&key));
}

#[tokio::test]
async fn a_committed_root_reference_overrides_an_obsolete_direct_root() {
    let mut io = LaggingReplica::default();
    let receipt = candidate(&io);
    let old_root = io.actual(&receipt.root_key).unwrap();
    io.direct_overrides
        .insert(receipt.root_key.clone(), Some(old_root));
    io.put(
        &receipt.root_key,
        encode_manifest(&BlobManifest {
            generation: receipt.generation.clone(),
            length: 2,
            chunks: 2,
            digest: "00".repeat(32),
        })
        .unwrap(),
        11,
    );
    let before = io.committed.lock().unwrap().clone();

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Referenced
    );

    let after = io.committed.lock().unwrap();
    assert_eq!(before.len(), after.len());
    for (key, entry) in before {
        let retained = after
            .get(&key)
            .expect("referenced generation must be retained");
        assert_eq!(retained.value, entry.value);
        assert_eq!(retained.revision, entry.revision);
    }
    assert!(io.purged.lock().unwrap().is_empty());
}
