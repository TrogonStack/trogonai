use serde::{Deserialize, Serialize};

use crate::state_blob::{
    chunk_key, decode_receipt, parse_manifest, receipt_key, BlobEntry, BlobKv, NatsBlobKv,
    ReceiptPhase,
};
use crate::store::{PayloadLimit, StoreError};

const CONTROL_KEY: &str = "blob.gc.control";
const BATCH_SIZE: usize = 16;
const LEASE_MS: i64 = 55_000;
const RETIRE_AGE_MS: i64 = 60_000;

#[derive(Debug, Clone)]
pub struct ReceiptRecord {
    pub key: String,
    pub sequence: u64,
}

pub trait ReceiptScan {
    fn high_water(&self) -> impl std::future::Future<Output = Result<u64, StoreError>> + Send;
    fn next_receipt(
        &self,
        from: u64,
    ) -> impl std::future::Future<Output = Result<Option<ReceiptRecord>, StoreError>> + Send;
}

impl ReceiptScan for NatsBlobKv<'_> {
    async fn high_water(&self) -> Result<u64, StoreError> {
        let mut stream = self.kv.stream.clone();
        stream
            .info()
            .await
            .map(|info| info.state.last_sequence)
            .map_err(|e| StoreError::Kv(e.to_string()))
    }

    async fn next_receipt(&self, from: u64) -> Result<Option<ReceiptRecord>, StoreError> {
        let filter = format!("{}blob.receipt.*", self.kv.prefix);
        match self
            .kv
            .stream
            .get_first_raw_message_by_subject(filter, from)
            .await
        {
            Ok(message) => {
                let key = message
                    .subject
                    .strip_prefix(&self.kv.prefix)
                    .ok_or_else(|| StoreError::Kv("receipt subject outside state bucket".into()))?;
                Ok(Some(ReceiptRecord {
                    key: key.to_owned(),
                    sequence: message.sequence,
                }))
            }
            Err(e)
                if e.kind()
                    == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound =>
            {
                Ok(None)
            }
            Err(e) => Err(StoreError::Kv(e.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reclaim {
    Referenced,
    Retained,
    Retired,
    Raced,
}

/// Rechecks the root after fencing its expected revision. An open receipt is
/// retained because a paused writer may still create chunks after this pass.
pub async fn reclaim<IO: BlobKv + Sync>(
    io: &IO,
    key: &str,
    now: i64,
) -> Result<Reclaim, StoreError> {
    reclaim_bounded(io, key, now, PayloadLimit::unbounded()).await
}

pub async fn reclaim_bounded<IO: BlobKv + Sync>(
    io: &IO,
    key: &str,
    now: i64,
    limit: PayloadLimit,
) -> Result<Reclaim, StoreError> {
    let Some(entry) = io.authoritative_entry_bounded(key, limit).await? else {
        return Ok(Reclaim::Retired);
    };
    if entry.deleted {
        return Ok(Reclaim::Retired);
    }
    let receipt = decode_receipt(&entry.value)?;
    if receipt_key(&receipt.generation) != key {
        return Err(StoreError::Kv(
            "receipt generation does not match key".into(),
        ));
    }
    if now.saturating_sub(receipt.created_at) < RETIRE_AGE_MS {
        return Ok(Reclaim::Retained);
    }
    if crate::store::resolve_origin_key_bounded(io, &receipt.origin, limit).await?
        != receipt.root_key
    {
        return Err(StoreError::Kv(
            "blob receipt root is not authoritative".into(),
        ));
    }
    let root_key = &receipt.root_key;
    let root = io.authoritative_entry_bounded(root_key, limit).await?;
    if references(&root, &receipt.origin, &receipt.generation)? {
        return Ok(Reclaim::Referenced);
    }
    let observed_revision = root.as_ref().map(|root| root.revision).unwrap_or(0);
    if observed_revision < receipt.expected_revision {
        return Ok(Reclaim::Raced);
    }
    if observed_revision == receipt.expected_revision {
        let fence = match &root {
            Some(root) => {
                io.update(root_key, root.value.clone(), observed_revision)
                    .await
            }
            None => io.create(root_key, Vec::new()).await,
        };
        match fence {
            Ok(_) => {}
            Err(StoreError::CasConflict) => return Ok(Reclaim::Raced),
            Err(e) => return Err(e),
        }
    }
    let current = io.authoritative_entry_bounded(root_key, limit).await?;
    if references(&current, &receipt.origin, &receipt.generation)? {
        return Ok(Reclaim::Referenced);
    }
    if current.as_ref().map(|root| root.revision).unwrap_or(0) <= receipt.expected_revision {
        return Ok(Reclaim::Raced);
    }
    for index in 0..receipt.chunks {
        let chunk_key = chunk_key(&receipt.generation, index);
        if let Some(chunk) = io.authoritative_entry_bounded(&chunk_key, limit).await? {
            if !chunk.deleted {
                io.purge(&chunk_key, chunk.revision).await?;
            }
        }
    }
    if receipt.phase == ReceiptPhase::Open {
        return Ok(Reclaim::Retained);
    }
    io.purge(key, entry.revision).await?;
    Ok(Reclaim::Retired)
}

fn references(
    root: &Option<BlobEntry>,
    origin: &str,
    generation: &str,
) -> Result<bool, StoreError> {
    match root {
        Some(root) if !root.deleted && !root.value.is_empty() => {
            if let Some(manifest) = parse_manifest(&root.value)? {
                return Ok(manifest.generation == generation);
            }
            let legacy: crate::store::OriginState = serde_json::from_slice(&root.value)?;
            if legacy.origin != origin {
                return Err(StoreError::Kv(
                    "legacy root origin does not match receipt".into(),
                ));
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Cursor {
    next: u64,
    high_water: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Control {
    owner: String,
    until: i64,
    cursor: Cursor,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepResult {
    pub claimed: bool,
    pub examined: usize,
    pub retired: usize,
    pub more_work: bool,
}

pub async fn sweep_batch<IO: BlobKv + ReceiptScan + Sync>(
    io: &IO,
    owner: &str,
    now: i64,
) -> Result<SweepResult, StoreError> {
    sweep_batch_bounded(io, owner, now, PayloadLimit::unbounded()).await
}

pub async fn sweep_batch_bounded<IO: BlobKv + ReceiptScan + Sync>(
    io: &IO,
    owner: &str,
    now: i64,
    limit: PayloadLimit,
) -> Result<SweepResult, StoreError> {
    let entry = io.entry(CONTROL_KEY).await?;
    let mut control = match &entry {
        Some(entry) if !entry.deleted && !entry.value.is_empty() => {
            serde_json::from_slice::<Control>(&entry.value)?
        }
        _ => Control {
            owner: owner.to_owned(),
            until: 0,
            cursor: Cursor::default(),
        },
    };
    if control.until > now && control.owner != owner {
        return Ok(SweepResult::default());
    }
    control.owner = owner.to_owned();
    control.until = now.saturating_add(LEASE_MS);
    if control.cursor.next == 0 || control.cursor.next > control.cursor.high_water {
        control.cursor.next = 1;
        control.cursor.high_water = io.high_water().await?;
    }
    let encoded = serde_json::to_vec(&control)?;
    let revision = match entry {
        Some(entry) => io.update(CONTROL_KEY, encoded, entry.revision).await,
        None => io.create(CONTROL_KEY, encoded).await,
    };
    let revision = match revision {
        Ok(revision) => revision,
        Err(StoreError::CasConflict) => return Ok(SweepResult::default()),
        Err(e) => return Err(e),
    };
    let mut result = SweepResult {
        claimed: true,
        ..SweepResult::default()
    };
    for _ in 0..BATCH_SIZE {
        let Some(record) = io.next_receipt(control.cursor.next).await? else {
            control.cursor.next = 0;
            break;
        };
        if record.sequence > control.cursor.high_water {
            control.cursor.next = 0;
            break;
        }
        control.cursor.next = record.sequence.saturating_add(1);
        result.examined += 1;
        match reclaim_bounded(io, &record.key, now, limit).await {
            Ok(Reclaim::Retired) => result.retired += 1,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(err = %e, key = %record.key, "state blob reclamation deferred")
            }
        }
        if control.cursor.next > control.cursor.high_water {
            break;
        }
    }
    result.more_work = control.cursor.next != 0 && control.cursor.next <= control.cursor.high_water;
    match io
        .update(CONTROL_KEY, serde_json::to_vec(&control)?, revision)
        .await
    {
        Ok(_) | Err(StoreError::CasConflict) => {}
        Err(e) => return Err(e),
    }
    Ok(result)
}

pub fn start(
    nc: async_nats::Client,
    kv: async_nats::jetstream::kv::Store,
    clock: crate::clock::ServerClock,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let owner = format!("{:032x}", rand::random::<u128>());
        let mut delay = std::time::Duration::ZERO;
        loop {
            if !*shutdown.borrow() {
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(delay) => {
                    let io = NatsBlobKv { kv: &kv };
                    let limit = PayloadLimit::from_max_payload(nc.server_info().max_payload);
                    delay = match sweep_batch_bounded(&io, &owner, clock.now(), limit).await {
                        Ok(result) if result.more_work => std::time::Duration::from_millis(100),
                        Ok(_) => std::time::Duration::from_secs(60),
                        Err(e) => {
                            tracing::warn!(err = %e, "state blob garbage collection deferred");
                            std::time::Duration::from_secs(60)
                        }
                    };
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || !*shutdown.borrow() {
                        return;
                    }
                }
            }
        }
    });
}
