//! In-memory blob store for collector safety tests.

use std::collections::BTreeMap;
use std::sync::Mutex;

use durable_nats::blob_gc::{ReceiptRecord, ReceiptScan};
use durable_nats::state_blob::{
    chunk_key, encode_manifest, encode_receipt, receipt_key, BlobEntry, BlobKv, BlobManifest,
    GenerationReceipt, ReceiptPhase,
};
use durable_nats::store::{kv_key, StoreError};

#[derive(Default)]
pub struct Memory {
    entries: Mutex<BTreeMap<String, BlobEntry>>,
    sequence: Mutex<u64>,
    inject_on_purge: Mutex<Option<(String, Vec<u8>)>>,
}

impl Memory {
    pub fn put(&self, key: &str, value: Vec<u8>) -> u64 {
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

    pub fn present(&self, key: &str) -> bool {
        self.entries.lock().unwrap().contains_key(key)
    }

    pub fn inject_on_purge(&self, key: String, value: Vec<u8>) {
        *self.inject_on_purge.lock().unwrap() = Some((key, value));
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
        if let Some((injected_key, value)) = self.inject_on_purge.lock().unwrap().take() {
            self.put(&injected_key, value);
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

pub fn receipt(
    origin: &str,
    generation: u128,
    expected_revision: u64,
    phase: ReceiptPhase,
) -> GenerationReceipt {
    GenerationReceipt {
        origin: origin.to_owned(),
        root_key: kv_key(origin),
        expected_revision,
        generation: format!("{generation:032x}"),
        chunks: 2,
        created_at: 1_000,
        phase,
    }
}

pub fn manifest(generation: &str) -> Vec<u8> {
    encode_manifest(&BlobManifest {
        generation: generation.to_owned(),
        length: 2,
        chunks: 2,
        digest: "00".repeat(32),
    })
    .unwrap()
}

pub fn add_generation(io: &Memory, receipt: &GenerationReceipt) {
    io.put(
        &receipt_key(&receipt.generation),
        encode_receipt(receipt).unwrap(),
    );
    io.put(&chunk_key(&receipt.generation, 0), vec![1]);
    io.put(&chunk_key(&receipt.generation, 1), vec![2]);
}
