use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use durable_nats::state_blob::{load_origin, save_origin, BlobEntry, BlobKv};

use durable_nats::clock::ServerClock;
use durable_nats::pipeline::{
    execute_request_with_io, flush_outbox, ExecuteOptions, OutboxStatus, PipelineIo,
};
use durable_nats::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest, RequestHead, VERSION};
use durable_nats::recovery::OutboxRecovery;
use durable_nats::store::{Cache, CacheEntry, OriginState, PayloadLimit, StoreError};
use serde_json::value::RawValue;

const ORIGIN: &str = "legacy-at-cap";
const TIMERS: usize = 140;

struct AtCapacity {
    storage: MemoryBlobKv,
    limit: PayloadLimit,
    original_promises: serde_json::Value,
    published: Mutex<Vec<String>>,
}

impl AtCapacity {
    fn legacy() -> Self {
        Self::with_timers(TIMERS)
    }

    fn with_timers(timers: usize) -> Self {
        let mut state = OriginState::new(ORIGIN);
        for n in 0..timers {
            let request = request(
                "promise.create",
                serde_json::json!({"id": format!("p-{n}"), "timeoutAt": 60_000, "param": {}, "tags": {}}),
            );
            durable_nats::handler::dispatch(&mut state, &request, None, None, 1_000, false);
        }
        state.timeouts.clear();
        let mut encoded = serde_json::to_value(&state).unwrap();
        encoded.as_object_mut().unwrap().remove("timeout_namespace");
        let original_promises = encoded["promises"].clone();
        let legacy_bytes = serde_json::to_vec(&encoded).unwrap();
        let limit = PayloadLimit::from_max_payload(legacy_bytes.len() + 256);
        assert_eq!(limit.bytes(), legacy_bytes.len());
        limit.check(&legacy_bytes).unwrap();
        Self {
            storage: MemoryBlobKv::new(legacy_bytes, limit),
            limit,
            original_promises,
            published: Mutex::new(Vec::new()),
        }
    }

    async fn assert_domain_preserved(&self) {
        let (stored, _) = load_origin(&self.storage, ORIGIN, self.limit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(&stored.promises).unwrap(),
            self.original_promises
        );
        assert_eq!(
            stored.promises.len(),
            self.original_promises.as_object().unwrap().len()
        );
    }
}

struct MemoryBlobKv {
    entries: Mutex<HashMap<String, BlobEntry>>,
    sequence: AtomicU64,
    limit: PayloadLimit,
    fault: Mutex<Option<&'static str>>,
}

impl MemoryBlobKv {
    fn new(legacy: Vec<u8>, limit: PayloadLimit) -> Self {
        let entry = BlobEntry {
            value: legacy,
            revision: 1,
            deleted: false,
        };
        Self {
            entries: Mutex::new(HashMap::from([(
                durable_nats::store::kv_key(ORIGIN),
                entry,
            )])),
            sequence: AtomicU64::new(1),
            limit,
            fault: Mutex::new(None),
        }
    }
}

impl BlobKv for MemoryBlobKv {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        Ok(self.entries.lock().unwrap().get(key).cloned())
    }
    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.update(key, value, 0).await
    }
    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        self.limit.check(&value)?;
        let mut fault = self.fault.lock().unwrap();
        let applies = match *fault {
            Some("chunk") => key.starts_with("blob.chunk."),
            Some("seal") => key.starts_with("blob.receipt.") && revision != 0,
            Some("cas" | "ambiguous") => key == durable_nats::store::kv_key(ORIGIN),
            _ => false,
        };
        let fault = if applies { fault.take() } else { None };
        if let Some("chunk" | "seal") = fault {
            return Err(StoreError::Kv("injected storage failure".to_owned()));
        }
        let mut entries = self.entries.lock().unwrap();
        if entries.get(key).map(|e| e.revision).unwrap_or(0) != revision {
            return Err(StoreError::CasConflict);
        }
        if fault == Some("cas") {
            let current = entries.get_mut(key).unwrap();
            current.revision = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
            return Err(StoreError::CasConflict);
        }
        let next = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        entries.insert(
            key.to_owned(),
            BlobEntry {
                value,
                revision: next,
                deleted: false,
            },
        );
        if fault == Some("ambiguous") {
            return Err(StoreError::Kv(
                "lost acknowledgment after commit".to_owned(),
            ));
        }
        Ok(next)
    }
    async fn purge(&self, key: &str, revision: u64) -> Result<(), StoreError> {
        let mut entries = self.entries.lock().unwrap();
        if entries.get(key).is_some_and(|e| e.revision <= revision) {
            entries.remove(key);
        }
        Ok(())
    }
}

impl PipelineIo for AtCapacity {
    async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
        if !cache.contains_key(origin) {
            let (state, revision) = load_origin(&self.storage, origin, self.limit)
                .await?
                .unwrap();
            cache.insert(origin.to_owned(), CacheEntry { state, revision });
        }
        Ok(())
    }

    async fn save(
        &self,
        cache: &mut Cache,
        origin: &str,
        state: &OriginState,
        revision: u64,
    ) -> Result<u64, StoreError> {
        let new_revision = save_origin(&self.storage, origin, state, revision, self.limit).await?;
        cache.insert(
            origin.to_owned(),
            CacheEntry {
                state: state.clone(),
                revision: new_revision,
            },
        );
        Ok(new_revision)
    }

    async fn publish_messages(&self, messages: &[OutgoingMessage]) -> anyhow::Result<()> {
        assert!(messages.is_empty());
        Ok(())
    }

    async fn publish_timeouts(&self, timeouts: &[OutgoingTimeout]) -> anyhow::Result<()> {
        self.published
            .lock()
            .unwrap()
            .extend(timeouts.iter().map(|t| t.subject.clone()));
        Ok(())
    }
}

fn request(kind: &str, data: serde_json::Value) -> RawRequest {
    RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "payload-limit".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    }
}

#[tokio::test]
async fn reading_a_valid_legacy_origin_at_capacity_does_not_require_payload_headroom() {
    let io = AtCapacity::legacy();
    let clock = ServerClock::with_local_source(|| 1_000);
    let recovery = OutboxRecovery::new();
    let mut cache = HashMap::new();
    let result = execute_request_with_io(
        &io,
        None,
        &mut cache,
        ORIGIN,
        &request("promise.get", serde_json::json!({"id": "p-0"})),
        ExecuteOptions {
            now: 1_000,
            headers: None,
            debug: false,
            publish_outbox: true,
            server_url: "",
            retry_ttl: durable_nats::protocol::TASK_RETRY_TTL,
            clock: &clock,
            recovery: &recovery,
        },
    )
    .await;
    io.assert_domain_preserved().await;
    let response = result
        .expect("migration must not turn a valid read into StateTooLarge")
        .unwrap();
    let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["head"]["status"], 200);
    assert_eq!(response["data"]["promise"]["id"], "p-0");
}

#[tokio::test]
async fn recovery_migrates_a_valid_legacy_origin_without_payload_headroom() {
    let io = AtCapacity::legacy();
    let clock = ServerClock::with_local_source(|| 1_000);
    let mut status = OutboxStatus::Stalled;
    for _ in 0..20 {
        status = flush_outbox(&io, &mut HashMap::new(), ORIGIN, &clock).await;
        if status == OutboxStatus::Empty {
            break;
        }
    }
    io.assert_domain_preserved().await;
    assert_eq!(
        status,
        OutboxStatus::Empty,
        "valid legacy state must finish automatic migration"
    );
    {
        let published = io.published.lock().unwrap();
        assert_eq!(published.len(), TIMERS);
        assert_eq!(
            published
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            TIMERS
        );
    }
    assert_eq!(
        flush_outbox(&io, &mut HashMap::new(), ORIGIN, &clock).await,
        OutboxStatus::Empty
    );
    assert_eq!(io.published.lock().unwrap().len(), TIMERS);
}

#[tokio::test]
async fn an_empty_legacy_origin_at_its_exact_small_cap_migrates() {
    let io = AtCapacity::with_timers(0);
    let root = durable_nats::store::kv_key(ORIGIN);
    assert!(io.limit.bytes() < 200);
    assert_eq!(
        flush_outbox(
            &io,
            &mut HashMap::new(),
            ORIGIN,
            &ServerClock::with_local_source(|| 1_000)
        )
        .await,
        OutboxStatus::Empty
    );
    io.assert_domain_preserved().await;
    let head = io.storage.entry(&root).await.unwrap().unwrap();
    assert!(durable_nats::state_blob::parse_manifest(&head.value)
        .unwrap()
        .is_some());
    assert!(io
        .storage
        .entries
        .lock()
        .unwrap()
        .values()
        .all(|entry| entry.value.len() <= io.limit.bytes()));
}

#[tokio::test]
async fn ordinary_request_outbox_growth_is_still_rejected_at_the_legacy_budget() {
    let io = AtCapacity::with_timers(1);
    let (mut state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    state.messages.push(OutgoingMessage {
        key: "execute:p-0".to_owned(),
        address: "nats://workers".to_owned(),
        headers: None,
        message: RawValue::from_string("{}".to_owned()).unwrap(),
        confirm: false,
        lease: None,
    });
    let result = save_origin(&io.storage, ORIGIN, &state, revision, io.limit).await;
    assert!(matches!(result, Err(StoreError::PayloadTooLarge { .. })));
    io.assert_domain_preserved().await;
    assert!(io
        .storage
        .entries
        .lock()
        .unwrap()
        .keys()
        .all(|key| !key.starts_with("blob.")));
}

#[tokio::test]
async fn failed_prewrite_and_seal_never_publish_a_partial_root() {
    for fault in ["chunk", "seal", "cas"] {
        let io = AtCapacity::with_timers(0);
        let (state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
            .await
            .unwrap()
            .unwrap();
        *io.storage.fault.lock().unwrap() = Some(fault);
        assert!(save_origin(&io.storage, ORIGIN, &state, revision, io.limit)
            .await
            .is_err());
        io.assert_domain_preserved().await;
        let root = io
            .storage
            .entry(&durable_nats::store::kv_key(ORIGIN))
            .await
            .unwrap()
            .unwrap();
        assert!(durable_nats::state_blob::parse_manifest(&root.value)
            .unwrap()
            .is_none());
        let receipts: Vec<_> = io
            .storage
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.starts_with("blob.receipt."))
            .map(|(_, entry)| durable_nats::state_blob::decode_receipt(&entry.value).unwrap())
            .collect();
        assert_eq!(receipts.len(), 1);
        let expected = if fault == "cas" {
            durable_nats::state_blob::ReceiptPhase::Sealed
        } else {
            durable_nats::state_blob::ReceiptPhase::Open
        };
        assert_eq!(receipts[0].phase, expected);
    }
}

#[tokio::test]
async fn a_lost_root_acknowledgment_keeps_a_readable_generation_and_custody_receipt() {
    let io = AtCapacity::with_timers(0);
    let (state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    *io.storage.fault.lock().unwrap() = Some("ambiguous");
    assert!(save_origin(&io.storage, ORIGIN, &state, revision, io.limit)
        .await
        .is_err());
    io.assert_domain_preserved().await;
    assert!(io
        .storage
        .entries
        .lock()
        .unwrap()
        .iter()
        .any(|(key, entry)| key.starts_with("blob.receipt.")
            && durable_nats::state_blob::decode_receipt(&entry.value)
                .unwrap()
                .phase
                == durable_nats::state_blob::ReceiptPhase::Sealed));
}

#[tokio::test]
async fn corrupt_or_missing_immutable_chunks_fail_closed() {
    for corrupt in [false, true] {
        let io = AtCapacity::with_timers(0);
        let (state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
            .await
            .unwrap()
            .unwrap();
        save_origin(&io.storage, ORIGIN, &state, revision, io.limit)
            .await
            .unwrap();
        {
            let mut entries = io.storage.entries.lock().unwrap();
            let key = entries
                .keys()
                .find(|key| key.starts_with("blob.chunk."))
                .unwrap()
                .clone();
            if corrupt {
                entries.get_mut(&key).unwrap().value[0] ^= 1;
            } else {
                entries.remove(&key);
            }
        }
        assert!(load_origin(&io.storage, ORIGIN, io.limit).await.is_err());
    }
}

#[tokio::test]
async fn a_reader_retries_when_collection_removes_a_replaced_generation() {
    use std::sync::atomic::AtomicBool;
    let io = AtCapacity::with_timers(0);
    let (state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    save_origin(&io.storage, ORIGIN, &state, revision, io.limit)
        .await
        .unwrap();
    struct Replaced<'a> {
        inner: &'a MemoryBlobKv,
        replaced: AtomicBool,
        value: Vec<u8>,
    }
    impl BlobKv for Replaced<'_> {
        async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
            if key.starts_with("blob.chunk.") && !self.replaced.swap(true, Ordering::SeqCst) {
                let root = durable_nats::store::kv_key(ORIGIN);
                let revision = self.inner.entry(&root).await?.unwrap().revision;
                self.inner
                    .update(&root, self.value.clone(), revision)
                    .await?;
                self.inner
                    .entries
                    .lock()
                    .unwrap()
                    .retain(|key, _| !key.starts_with("blob.chunk."));
            }
            self.inner.entry(key).await
        }
        async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
            self.inner.create(key, value).await
        }
        async fn update(&self, key: &str, value: Vec<u8>, rev: u64) -> Result<u64, StoreError> {
            self.inner.update(key, value, rev).await
        }
        async fn purge(&self, key: &str, rev: u64) -> Result<(), StoreError> {
            self.inner.purge(key, rev).await
        }
    }
    let mut replacement = serde_json::to_value(&state).unwrap();
    replacement
        .as_object_mut()
        .unwrap()
        .remove("timeout_namespace");
    let raced = Replaced {
        inner: &io.storage,
        replaced: AtomicBool::new(false),
        value: serde_json::to_vec(&replacement).unwrap(),
    };
    let (loaded, _) = load_origin(&raced, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    assert!(raced.replaced.load(Ordering::SeqCst));
    assert!(loaded.promises.is_empty());
}

#[tokio::test]
async fn migration_host_entries_do_not_let_user_updates_hide_from_the_budget() {
    let io = AtCapacity::with_timers(1);
    let clock = ServerClock::with_local_source(|| 1_000);
    struct NeverPublishes<'a>(&'a AtCapacity);
    impl PipelineIo for NeverPublishes<'_> {
        async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
            self.0.load(cache, origin).await
        }
        async fn save(
            &self,
            cache: &mut Cache,
            origin: &str,
            state: &OriginState,
            rev: u64,
        ) -> Result<u64, StoreError> {
            self.0.save(cache, origin, state, rev).await
        }
        async fn publish_messages(&self, _: &[OutgoingMessage]) -> anyhow::Result<()> {
            Ok(())
        }
        async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
            anyhow::bail!("offline")
        }
    }
    assert_eq!(
        flush_outbox(&NeverPublishes(&io), &mut HashMap::new(), ORIGIN, &clock).await,
        OutboxStatus::Stalled
    );
    let (mut state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.timeouts.len(), 1);
    assert_eq!(
        state.timeouts[0].source,
        durable_nats::protocol::TimeoutSource::Migration
    );
    let subject = state.timeouts[0].subject.clone();
    durable_nats::tasks::upsert_timeout(
        &mut state,
        OutgoingTimeout {
            source: durable_nats::protocol::TimeoutSource::Request,
            op: "purge".to_owned(),
            subject,
            schedule_at: String::new(),
            target: String::new(),
            headers: None,
            message: None,
            lease: None,
        },
    );
    assert_eq!(state.timeouts.len(), 1);
    assert_eq!(
        state.timeouts[0].source,
        durable_nats::protocol::TimeoutSource::Request
    );
    assert!(matches!(
        save_origin(&io.storage, ORIGIN, &state, revision, io.limit).await,
        Err(StoreError::PayloadTooLarge { .. })
    ));
}

#[tokio::test]
async fn an_outage_does_not_accumulate_more_than_one_migration_batch() {
    let io = AtCapacity::legacy();
    let clock = ServerClock::with_local_source(|| 1_000);
    struct Offline<'a>(&'a AtCapacity);
    impl PipelineIo for Offline<'_> {
        async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
            self.0.load(cache, origin).await
        }
        async fn save(
            &self,
            cache: &mut Cache,
            origin: &str,
            state: &OriginState,
            rev: u64,
        ) -> Result<u64, StoreError> {
            self.0.save(cache, origin, state, rev).await
        }
        async fn publish_messages(&self, _: &[OutgoingMessage]) -> anyhow::Result<()> {
            Ok(())
        }
        async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
            anyhow::bail!("offline")
        }
    }
    for _ in 0..25 {
        assert_eq!(
            flush_outbox(&Offline(&io), &mut HashMap::new(), ORIGIN, &clock).await,
            OutboxStatus::Stalled
        );
        let (state, _) = load_origin(&io.storage, ORIGIN, io.limit)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.timeouts.len(), 16);
    }
    io.assert_domain_preserved().await;
}

#[tokio::test]
async fn collection_fences_an_actual_paused_writer_before_it_can_publish_a_partial_generation() {
    let io = AtCapacity::with_timers(0);
    let (state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    struct Paused<'a> {
        inner: &'a MemoryBlobKv,
        started: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }
    impl BlobKv for Paused<'_> {
        async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
            self.inner.entry(key).await
        }
        async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
            if key.starts_with("blob.chunk.") {
                self.started.notify_one();
                self.resume.notified().await;
            }
            self.inner.create(key, value).await
        }
        async fn update(&self, key: &str, value: Vec<u8>, rev: u64) -> Result<u64, StoreError> {
            self.inner.update(key, value, rev).await
        }
        async fn purge(&self, key: &str, rev: u64) -> Result<(), StoreError> {
            self.inner.purge(key, rev).await
        }
    }
    let paused = Paused {
        inner: &io.storage,
        started: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    };
    let writer = save_origin(&paused, ORIGIN, &state, revision, io.limit);
    let collector = async {
        let mut receipt_key = None;
        loop {
            paused.started.notified().await;
            if receipt_key.is_none() {
                receipt_key = io
                    .storage
                    .entries
                    .lock()
                    .unwrap()
                    .keys()
                    .find(|key| key.starts_with("blob.receipt."))
                    .cloned();
                let outcome = durable_nats::blob_gc::reclaim(
                    &io.storage,
                    receipt_key.as_ref().unwrap(),
                    i64::MAX / 2,
                )
                .await
                .unwrap();
                assert_eq!(outcome, durable_nats::blob_gc::Reclaim::Retained);
            }
            paused.resume.notify_one();
            let expected = io
                .storage
                .entries
                .lock()
                .unwrap()
                .get(receipt_key.as_ref().unwrap())
                .unwrap()
                .value
                .clone();
            let receipt = durable_nats::state_blob::decode_receipt(&expected).unwrap();
            let count = io
                .storage
                .entries
                .lock()
                .unwrap()
                .keys()
                .filter(|key| key.starts_with("blob.chunk."))
                .count();
            if count + 1 >= receipt.chunks as usize {
                break;
            }
            tokio::task::yield_now().await;
        }
        receipt_key.unwrap()
    };
    let (result, receipt) = tokio::join!(writer, collector);
    assert!(matches!(result, Err(StoreError::CasConflict)));
    io.assert_domain_preserved().await;
    assert_eq!(
        durable_nats::blob_gc::reclaim(&io.storage, &receipt, i64::MAX / 2)
            .await
            .unwrap(),
        durable_nats::blob_gc::Reclaim::Retired
    );
    assert!(io
        .storage
        .entries
        .lock()
        .unwrap()
        .keys()
        .all(|key| !key.starts_with("blob.")));
}

#[tokio::test]
async fn migration_does_not_reclassify_an_existing_request_timer_as_host_metadata() {
    let io = AtCapacity::with_timers(1);
    let (mut state, revision) = load_origin(&io.storage, ORIGIN, io.limit)
        .await
        .unwrap()
        .unwrap();
    durable_nats::promises::append_promise_timeout(&mut state, "p-0");
    let mut value = serde_json::to_value(&state).unwrap();
    value.as_object_mut().unwrap().remove("timeout_namespace");
    let limit = PayloadLimit::from_max_payload(serde_json::to_vec(&value).unwrap().len() + 256);
    let mut io = io;
    io.limit = limit;
    io.storage.limit = limit;
    io.storage
        .update(
            &durable_nats::store::kv_key(ORIGIN),
            serde_json::to_vec(&value).unwrap(),
            revision,
        )
        .await
        .unwrap();
    struct Reject<'a>(&'a AtCapacity);
    impl PipelineIo for Reject<'_> {
        async fn load(&self, cache: &mut Cache, origin: &str) -> Result<(), StoreError> {
            self.0.load(cache, origin).await
        }
        async fn save(
            &self,
            cache: &mut Cache,
            origin: &str,
            state: &OriginState,
            rev: u64,
        ) -> Result<u64, StoreError> {
            self.0.save(cache, origin, state, rev).await
        }
        async fn publish_messages(&self, _: &[OutgoingMessage]) -> anyhow::Result<()> {
            Ok(())
        }
        async fn publish_timeouts(&self, _: &[OutgoingTimeout]) -> anyhow::Result<()> {
            anyhow::bail!("offline")
        }
    }
    assert_eq!(
        flush_outbox(
            &Reject(&io),
            &mut HashMap::new(),
            ORIGIN,
            &ServerClock::with_local_source(|| 1_000)
        )
        .await,
        OutboxStatus::Stalled
    );
    let (loaded, _) = load_origin(&io.storage, ORIGIN, limit)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.timeouts.len(), 1);
    assert_eq!(
        loaded.timeouts[0].source,
        durable_nats::protocol::TimeoutSource::Request
    );
}

async fn assert_origin_receipt_fits_legacy_capacity(length: usize, legacy_key: bool) {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let origin = "o".repeat(length);
    let mut legacy = serde_json::to_value(OriginState::new(&origin)).unwrap();
    legacy.as_object_mut().unwrap().remove("timeout_namespace");
    let bytes = serde_json::to_vec(&legacy).unwrap();
    let limit = PayloadLimit::from_max_payload(bytes.len() + 256);
    let storage = MemoryBlobKv::new(bytes, limit);
    let physical_key = if legacy_key {
        URL_SAFE_NO_PAD.encode(origin.as_bytes())
    } else {
        durable_nats::store::kv_key(&origin)
    };
    {
        let mut entries = storage.entries.lock().unwrap();
        let entry = entries
            .remove(&durable_nats::store::kv_key(ORIGIN))
            .unwrap();
        entries.insert(physical_key, entry);
    }
    let io = AtCapacity {
        storage,
        limit,
        original_promises: serde_json::json!({}),
        published: Mutex::new(Vec::new()),
    };
    assert_eq!(
        flush_outbox(
            &io,
            &mut HashMap::new(),
            &origin,
            &ServerClock::with_local_source(|| 1_000)
        )
        .await,
        OutboxStatus::Empty,
        "origin length {length}, legacy key {legacy_key}, valid cap {}",
        limit.bytes()
    );
    let (loaded, _) = load_origin(&io.storage, &origin, limit)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.origin, origin);
    assert!(loaded.promises.is_empty());
    assert!(io
        .storage
        .entries
        .lock()
        .unwrap()
        .values()
        .all(|entry| entry.value.len() <= limit.bytes()));
}

macro_rules! receipt_capacity_case {
    ($name:ident, $length:expr, $legacy:expr) => {
        #[tokio::test]
        async fn $name() {
            assert_origin_receipt_fits_legacy_capacity($length, $legacy).await;
        }
    };
}

receipt_capacity_case!(receipt_fits_100_byte_origin_at_capacity, 100, false);
receipt_capacity_case!(receipt_fits_1024_byte_origin_at_capacity, 1024, false);
receipt_capacity_case!(receipt_fits_max_origin_at_capacity, 4096, false);
receipt_capacity_case!(receipt_fits_100_byte_legacy_origin_at_capacity, 100, true);
receipt_capacity_case!(receipt_fits_1024_byte_legacy_origin_at_capacity, 1024, true);
receipt_capacity_case!(receipt_fits_max_legacy_origin_at_capacity, 4096, true);

#[test]
fn receipt_open_and_sealed_phases_have_fixed_overhead_and_validate_boundaries() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use durable_nats::state_blob::{
        decode_receipt, encode_receipt, GenerationReceipt, ReceiptPhase,
    };
    for origin in [
        "x".repeat(100),
        "x".repeat(1024),
        "x".repeat(4096),
        "\"💾\n".repeat(20),
    ] {
        for root_key in [
            durable_nats::store::kv_key(&origin),
            URL_SAFE_NO_PAD.encode(origin.as_bytes()),
        ] {
            let mut legacy = serde_json::to_value(OriginState::new(&origin)).unwrap();
            legacy.as_object_mut().unwrap().remove("timeout_namespace");
            let capacity = serde_json::to_vec(&legacy).unwrap().len();
            let mut sizes = Vec::new();
            for phase in [ReceiptPhase::Open, ReceiptPhase::Sealed] {
                let receipt = GenerationReceipt {
                    origin: origin.clone(),
                    root_key: root_key.clone(),
                    expected_revision: u64::MAX,
                    generation: "0123456789abcdef0123456789abcdef".to_owned(),
                    chunks: 128,
                    created_at: i64::MIN,
                    phase,
                };
                let bytes = encode_receipt(&receipt).unwrap();
                assert!(bytes.len() <= capacity);
                sizes.push(bytes.len());
                let decoded = decode_receipt(&bytes).unwrap();
                assert_eq!(decoded.origin, receipt.origin);
                assert_eq!(decoded.root_key, receipt.root_key);
                assert_eq!(decoded.expected_revision, u64::MAX);
                assert_eq!(decoded.created_at, i64::MIN);
                assert_eq!(decoded.phase, phase);
                assert_eq!(decoded.generation, receipt.generation);
                assert!(decode_receipt(&bytes[..bytes.len() - 1]).is_err());
                let mut invalid = bytes;
                *invalid.last_mut().unwrap() = 2;
                assert!(decode_receipt(&invalid).is_err());
            }
            assert_eq!(sizes[0], sizes[1]);
        }
    }
}
