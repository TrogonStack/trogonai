use std::collections::BTreeMap;
use std::sync::Mutex;

use durable_nats::blob_gc::{reclaim, sweep_batch, ReceiptRecord, ReceiptScan, Reclaim};
use durable_nats::state_blob::{
    chunk_key, encode_manifest, encode_receipt, receipt_key, BlobEntry, BlobKv, BlobManifest,
    GenerationReceipt, ReceiptPhase,
};
use durable_nats::store::{kv_key, StoreError};

#[derive(Default)]
struct Memory {
    entries: Mutex<BTreeMap<String, BlobEntry>>,
    sequence: Mutex<u64>,
    publish_during_fence: Mutex<Option<(String, Vec<u8>)>>,
    pause_chunk_purge: Mutex<Option<(String, Vec<u8>)>>,
    fail_update: std::sync::atomic::AtomicBool,
    fail_purge: std::sync::atomic::AtomicBool,
}

impl Memory {
    fn put(&self, key: &str, value: Vec<u8>) -> u64 {
        let mut sequence = self.sequence.lock().unwrap();
        *sequence += 1;
        self.entries.lock().unwrap().insert(
            key.to_owned(),
            BlobEntry {
                value,
                revision: *sequence,
                deleted: false,
            },
        );
        *sequence
    }

    fn present(&self, key: &str) -> bool {
        self.entries.lock().unwrap().contains_key(key)
    }
}

impl BlobKv for Memory {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.update(key, value, 0).await
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        if self
            .fail_update
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Kv("injected unknown update outcome".into()));
        }
        let replacement = self.publish_during_fence.lock().unwrap().take();
        if let Some((root_key, root_value)) = replacement {
            self.put(&root_key, root_value);
        }
        let current = self
            .entries
            .lock()
            .unwrap()
            .get(key)
            .map(|entry| entry.revision)
            .unwrap_or(0);
        if current != revision {
            return Err(StoreError::CasConflict);
        }
        Ok(self.put(key, value))
    }

    async fn purge(&self, key: &str, revision: u64) -> Result<(), StoreError> {
        if self
            .fail_purge
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Kv("injected chunk cleanup failure".into()));
        }
        let replacement = self.pause_chunk_purge.lock().unwrap().take();
        if let Some((receipt_key, receipt_value)) = replacement {
            self.put(&receipt_key, receipt_value);
        }
        let mut entries = self.entries.lock().unwrap();
        if entries
            .get(key)
            .is_some_and(|entry| entry.revision <= revision)
        {
            entries.remove(key);
        }
        Ok(())
    }
}

impl ReceiptScan for Memory {
    async fn high_water(&self) -> Result<u64, StoreError> {
        Ok(*self.sequence.lock().unwrap())
    }

    async fn next_receipt(&self, from: u64) -> Result<Option<ReceiptRecord>, StoreError> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(key, entry)| key.starts_with("blob.receipt.") && entry.revision >= from)
            .min_by_key(|(_, entry)| entry.revision)
            .map(|(key, entry)| ReceiptRecord {
                key: key.clone(),
                sequence: entry.revision,
            }))
    }
}

fn receipt(generation: u128, expected_revision: u64, phase: ReceiptPhase) -> GenerationReceipt {
    GenerationReceipt {
        origin: "origin".into(),
        root_key: kv_key("origin"),
        expected_revision,
        generation: format!("{generation:032x}"),
        chunks: 2,
        created_at: 1_000,
        phase,
    }
}

fn manifest(receipt: &GenerationReceipt) -> Vec<u8> {
    encode_manifest(&BlobManifest {
        generation: receipt.generation.clone(),
        length: 2,
        chunks: 2,
        digest: "00".repeat(32),
    })
    .unwrap()
}

fn add_generation(io: &Memory, receipt: &GenerationReceipt) {
    io.put(
        &receipt_key(&receipt.generation),
        encode_receipt(receipt).unwrap(),
    );
    io.put(&chunk_key(&receipt.generation, 0), vec![1]);
    io.put(&chunk_key(&receipt.generation, 1), vec![2]);
}

fn legacy_root() -> Vec<u8> {
    serde_json::to_vec(&durable_nats::store::OriginState::new("origin")).unwrap()
}

#[tokio::test]
async fn referenced_generations_are_never_reclaimed() {
    let io = Memory::default();
    let receipt = receipt(1, 0, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);
    io.put(&kv_key("origin"), manifest(&receipt));

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Referenced
    );

    assert!(io.present(&receipt_key(&receipt.generation)));
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
    assert!(io.present(&chunk_key(&receipt.generation, 1)));
}

#[tokio::test]
async fn reclaim_fences_a_paused_root_writer_before_deleting_its_sealed_generation() {
    let io = Memory::default();
    let root_key = kv_key("origin");
    let revision = io.put(&root_key, legacy_root());
    let receipt = receipt(2, revision, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Retired
    );

    assert!(matches!(
        io.update(&root_key, manifest(&receipt), revision).await,
        Err(StoreError::CasConflict)
    ));
    assert_eq!(
        io.entry(&root_key).await.unwrap().unwrap().value,
        legacy_root()
    );
    assert!(!io.present(&receipt_key(&receipt.generation)));
    assert!(!io.present(&chunk_key(&receipt.generation, 0)));
}

#[tokio::test]
async fn root_publication_winning_the_fence_race_keeps_all_chunks() {
    let io = Memory::default();
    let root_key = kv_key("origin");
    let revision = io.put(&root_key, legacy_root());
    let receipt = receipt(3, revision, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);
    *io.publish_during_fence.lock().unwrap() = Some((root_key, manifest(&receipt)));

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Raced
    );
    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Referenced
    );
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
}

#[tokio::test]
async fn open_receipts_track_chunks_written_after_a_reclaim_pass() {
    let io = Memory::default();
    let receipt = receipt(4, 0, ReceiptPhase::Open);
    add_generation(&io, &receipt);

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Retained
    );
    assert!(io.present(&receipt_key(&receipt.generation)));
    io.put(&chunk_key(&receipt.generation, 1), vec![9]);
    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_001)
            .await
            .unwrap(),
        Reclaim::Retained
    );
    assert!(!io.present(&chunk_key(&receipt.generation, 1)));
    assert!(matches!(
        io.create(&kv_key("origin"), manifest(&receipt)).await,
        Err(StoreError::CasConflict)
    ));

    let mut sealed = receipt.clone();
    sealed.phase = ReceiptPhase::Sealed;
    io.put(
        &receipt_key(&receipt.generation),
        encode_receipt(&sealed).unwrap(),
    );
    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_002)
            .await
            .unwrap(),
        Reclaim::Retired
    );
}

#[tokio::test]
async fn receipt_sealing_during_chunk_cleanup_is_retained_for_the_next_cycle() {
    let io = Memory::default();
    let mut receipt = receipt(5, 0, ReceiptPhase::Open);
    add_generation(&io, &receipt);
    receipt.phase = ReceiptPhase::Sealed;
    *io.pause_chunk_purge.lock().unwrap() = Some((
        receipt_key(&receipt.generation),
        encode_receipt(&receipt).unwrap(),
    ));

    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .unwrap(),
        Reclaim::Retained
    );
    assert!(io.present(&receipt_key(&receipt.generation)));
    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_001)
            .await
            .unwrap(),
        Reclaim::Retired
    );
}

#[tokio::test]
async fn captured_scan_cycles_do_not_starve_a_pinned_prefix_or_later_arrivals() {
    let io = Memory::default();
    let pinned = receipt(1, 0, ReceiptPhase::Sealed);
    add_generation(&io, &pinned);
    io.put(&kv_key("origin"), manifest(&pinned));
    for generation in 2..50 {
        add_generation(&io, &receipt(generation, 0, ReceiptPhase::Open));
    }
    let mut examined = 0;
    for round in 0..12 {
        add_generation(&io, &receipt(100 + round, 0, ReceiptPhase::Sealed));
        let result = sweep_batch(&io, "server", 100_000 + round as i64)
            .await
            .unwrap();
        assert!(result.claimed);
        assert!(result.examined <= 16);
        examined += result.examined;
    }
    assert!(examined > 50);
    assert!(io.present(&receipt_key(&pinned.generation)));
    assert!(!io.present(&receipt_key(&format!("{:032x}", 100))));
    assert!(!io.present(&chunk_key(&format!("{:032x}", 49), 0)));
}

#[tokio::test]
async fn garbage_collection_leadership_handoff_keeps_the_persisted_scan_position() {
    let io = Memory::default();
    for generation in 1..40 {
        add_generation(&io, &receipt(generation, 0, ReceiptPhase::Open));
    }
    let first = sweep_batch(&io, "first", 100_000).await.unwrap();
    assert_eq!(first.examined, 16);
    assert!(!sweep_batch(&io, "second", 100_001).await.unwrap().claimed);
    let next = sweep_batch(&io, "second", 200_000).await.unwrap();
    assert_eq!(next.examined, 16);
    assert!(!io.present(&chunk_key(&format!("{:032x}", 32), 0)));
    assert!(io.present(&chunk_key(&format!("{:032x}", 33), 0)));
}

#[tokio::test]
async fn an_unknown_root_fence_outcome_keeps_all_generation_custody() {
    let io = Memory::default();
    let revision = io.put(&kv_key("origin"), legacy_root());
    let receipt = receipt(8, revision, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);
    io.fail_update
        .store(true, std::sync::atomic::Ordering::SeqCst);

    assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
        .await
        .is_err());

    assert!(io.present(&receipt_key(&receipt.generation)));
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
    assert!(io.present(&chunk_key(&receipt.generation, 1)));
}

#[tokio::test]
async fn cleanup_failure_keeps_the_receipt_for_a_later_pass() {
    let io = Memory::default();
    let receipt = receipt(9, 0, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);
    io.fail_purge
        .store(true, std::sync::atomic::Ordering::SeqCst);

    assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
        .await
        .is_err());
    assert!(io.present(&receipt_key(&receipt.generation)));
    assert_eq!(
        reclaim(&io, &receipt_key(&receipt.generation), 100_001)
            .await
            .unwrap(),
        Reclaim::Retired
    );
}

#[tokio::test]
async fn a_corrupted_root_manifest_never_grants_reclamation_authority() {
    let io = Memory::default();
    let receipt = receipt(10, 0, ReceiptPhase::Sealed);
    add_generation(&io, &receipt);
    let mut encoded = manifest(&receipt);
    encoded.pop();
    io.put(&kv_key("origin"), encoded);

    assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
        .await
        .is_err());

    assert!(io.present(&receipt_key(&receipt.generation)));
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
}

#[tokio::test]
async fn a_receipt_cannot_fence_a_root_key_owned_by_server_metadata() {
    let io = Memory::default();
    let mut receipt = receipt(11, 0, ReceiptPhase::Sealed);
    receipt.root_key = "blob.gc.control".into();
    assert!(encode_receipt(&receipt).is_err());
    receipt.root_key = kv_key(&receipt.origin);
    add_generation(&io, &receipt);
    let mut corrupt = encode_receipt(&receipt).unwrap();
    corrupt[9 + receipt.origin.len()] = 2;
    io.put(&receipt_key(&receipt.generation), corrupt);

    assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
        .await
        .is_err());

    assert!(!io.present("blob.gc.control"));
    assert!(io.present(&receipt_key(&receipt.generation)));
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
}

#[tokio::test]
async fn bounded_scan_reports_remaining_work_until_the_captured_cycle_finishes() {
    let io = Memory::default();
    for generation in 1..19 {
        add_generation(&io, &receipt(generation, 0, ReceiptPhase::Open));
    }

    let first = sweep_batch(&io, "server", 100_000).await.unwrap();
    assert_eq!(first.examined, 16);
    assert!(first.more_work);
    add_generation(&io, &receipt(30, 0, ReceiptPhase::Open));
    let second = sweep_batch(&io, "server", 100_001).await.unwrap();
    assert_eq!(second.examined, 2);
    assert!(!second.more_work);
    assert!(io.present(&chunk_key(&format!("{:032x}", 30), 0)));
    assert!(sweep_batch(&io, "server", 100_002).await.unwrap().more_work);
}

#[tokio::test]
async fn an_unknown_or_foreign_legacy_root_does_not_authorize_chunk_cleanup() {
    for value in [
        b"unknown non-manifest root".to_vec(),
        serde_json::to_vec(&durable_nats::store::OriginState::new("foreign-origin")).unwrap(),
    ] {
        let io = Memory::default();
        let revision = io.put(&kv_key("origin"), value.clone());
        let receipt = receipt(12, revision, ReceiptPhase::Sealed);
        add_generation(&io, &receipt);

        assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
            .await
            .is_err());

        assert_eq!(
            io.entry(&kv_key("origin")).await.unwrap().unwrap().value,
            value
        );
        assert!(io.present(&receipt_key(&receipt.generation)));
        assert!(io.present(&chunk_key(&receipt.generation, 0)));
    }
}

#[tokio::test]
async fn duplicate_origin_heads_cannot_reclaim_a_generation_referenced_by_either_head() {
    use base64::Engine;
    let io = Memory::default();
    let owner = "o".repeat(1_025);
    let mut receipt = receipt(13, 0, ReceiptPhase::Sealed);
    receipt.origin = owner.clone();
    receipt.root_key = kv_key(&owner);
    add_generation(&io, &receipt);
    io.put(
        &receipt.root_key,
        serde_json::to_vec(&durable_nats::store::OriginState::new(&owner)).unwrap(),
    );
    let legacy = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(owner.as_bytes());
    io.put(&legacy, manifest(&receipt));

    assert!(reclaim(&io, &receipt_key(&receipt.generation), 100_000)
        .await
        .is_err());

    assert!(io.present(&receipt_key(&receipt.generation)));
    assert!(io.present(&chunk_key(&receipt.generation, 0)));
    assert!(io.present(&chunk_key(&receipt.generation, 1)));
}
