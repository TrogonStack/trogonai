use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::{OriginState, PayloadLimit, StoreError};

const MAGIC: &[u8] = b"DURABLE_BLOB\x01";
pub const MAX_CHUNKS: u32 = 128;

#[derive(Debug, Clone)]
pub struct BlobEntry {
    pub value: Vec<u8>,
    pub revision: u64,
    pub deleted: bool,
}

pub trait BlobKv {
    fn entry(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<BlobEntry>, StoreError>> + Send;
    fn authoritative_entry(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<Option<BlobEntry>, StoreError>> + Send {
        self.entry(key)
    }
    fn authoritative_entry_bounded(
        &self,
        key: &str,
        _limit: PayloadLimit,
    ) -> impl std::future::Future<Output = Result<Option<BlobEntry>, StoreError>> + Send {
        self.authoritative_entry(key)
    }
    fn create(
        &self,
        key: &str,
        value: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<u64, StoreError>> + Send;
    fn update(
        &self,
        key: &str,
        value: Vec<u8>,
        revision: u64,
    ) -> impl std::future::Future<Output = Result<u64, StoreError>> + Send;
    fn purge(
        &self,
        key: &str,
        revision: u64,
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send;
}

pub struct NatsBlobKv<'a> {
    pub kv: &'a async_nats::jetstream::kv::Store,
}

impl BlobKv for NatsBlobKv<'_> {
    async fn entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        if key.len() > 2048 {
            return self.authoritative_entry(key).await;
        }
        self.kv
            .entry(key)
            .await
            .map(|entry| {
                entry.map(|e| BlobEntry {
                    value: e.value.to_vec(),
                    revision: e.revision,
                    deleted: e.operation != async_nats::jetstream::kv::Operation::Put,
                })
            })
            .map_err(|e| StoreError::Kv(e.to_string()))
    }

    async fn authoritative_entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        self.authoritative_entry_bounded(key, PayloadLimit::unbounded())
            .await
    }

    async fn authoritative_entry_bounded(
        &self,
        key: &str,
        limit: PayloadLimit,
    ) -> Result<Option<BlobEntry>, StoreError> {
        let subject = format!("{}{key}", self.kv.prefix);
        let query_length =
            serde_json::to_vec(&serde_json::json!({ "last_by_subj": subject }))?.len();
        if limit
            .max_payload()
            .is_none_or(|max_payload| query_length > max_payload)
        {
            return scan_authoritative_entry(self, key).await;
        }
        match self
            .kv
            .stream
            .get_last_raw_message_by_subject(&subject)
            .await
        {
            Ok(message) => Ok(Some(blob_entry(message))),
            Err(error)
                if error.kind()
                    == async_nats::jetstream::stream::LastRawMessageErrorKind::NoMessageFound =>
            {
                Ok(None)
            }
            Err(error) => Err(StoreError::Kv(error.to_string())),
        }
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<u64, StoreError> {
        self.update(key, value, 0).await
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<u64, StoreError> {
        self.kv
            .update(key, value.into(), revision)
            .await
            .map_err(|e| {
                if is_revision_conflict(&e) {
                    StoreError::CasConflict
                } else {
                    StoreError::Kv(e.to_string())
                }
            })
    }

    async fn purge(&self, key: &str, revision: u64) -> Result<(), StoreError> {
        self.kv
            .stream
            .purge()
            .filter(format!("{}{key}", self.kv.prefix))
            .sequence(revision.saturating_add(1))
            .await
            .map(|_| ())
            .map_err(|e| StoreError::Kv(e.to_string()))
    }
}

/// `JSStreamWrongLastSequenceConstantErr`: a replicated stream refuses a stale
/// revision with this code, not 10071, while another write to the key is in
/// flight. async-nats has no constant for it and reports it as `Other`.
const WRONG_LAST_SEQUENCE_IN_FLIGHT: u64 = 10164;

fn is_revision_conflict(error: &async_nats::jetstream::kv::UpdateError) -> bool {
    error.kind() == async_nats::jetstream::kv::UpdateErrorKind::WrongLastRevision
        || std::iter::successors(std::error::Error::source(error), |cause| cause.source())
            .filter_map(|cause| cause.downcast_ref::<async_nats::jetstream::Error>())
            .any(|refusal| {
                serde_json::to_value(refusal.error_code())
                    .is_ok_and(|code| code == WRONG_LAST_SEQUENCE_IN_FLIGHT)
            })
}

fn blob_entry(message: async_nats::jetstream::message::StreamMessage) -> BlobEntry {
    let deleted = message
        .headers
        .get("KV-Operation")
        .is_some_and(|operation| matches!(operation.as_str(), "DEL" | "PURGE"));
    BlobEntry {
        value: message.payload.to_vec(),
        revision: message.sequence,
        deleted,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthoritySnapshot {
    created: i128,
    last_sequence: u64,
    leader: Option<String>,
    single_revision: bool,
}

struct AuthorityRecord {
    key: String,
    entry: BlobEntry,
}

trait AuthorityScan {
    fn snapshot(
        &self,
        key: &str,
    ) -> impl std::future::Future<Output = Result<AuthoritySnapshot, StoreError>> + Send;
    fn next(
        &self,
        key: &str,
        from: u64,
    ) -> impl std::future::Future<Output = Result<Option<AuthorityRecord>, StoreError>> + Send;
}

impl AuthorityScan for NatsBlobKv<'_> {
    async fn snapshot(&self, key: &str) -> Result<AuthoritySnapshot, StoreError> {
        let info = self
            .kv
            .stream
            .get_info()
            .await
            .map_err(|error| StoreError::Kv(error.to_string()))?;
        let leader = info
            .cluster
            .map(|cluster| {
                cluster
                    .leader
                    .filter(|leader| !leader.is_empty())
                    .ok_or(StoreError::CasConflict)
            })
            .transpose()?;
        // Retained history can expose an older head after a replacement is
        // removed, so those buckets need the stream-wide append sequence.
        let single_revision = info.config.max_messages_per_subject == 1;
        let last_sequence = if single_revision {
            match self.kv.stream.get_last_raw_message_by_subject(&self.authority_filter(key)).await {
                Ok(message) => message.sequence,
                Err(error) if error.kind() == async_nats::jetstream::stream::LastRawMessageErrorKind::NoMessageFound => 0,
                Err(error) => return Err(StoreError::Kv(error.to_string())),
            }
        } else {
            info.state.last_sequence
        };
        Ok(AuthoritySnapshot {
            created: info.created.unix_timestamp_nanos(),
            last_sequence,
            leader,
            single_revision,
        })
    }

    async fn next(&self, key: &str, from: u64) -> Result<Option<AuthorityRecord>, StoreError> {
        match self
            .kv
            .stream
            .get_first_raw_message_by_subject(self.authority_filter(key), from)
            .await
        {
            Ok(message) => {
                let key = message
                    .subject
                    .strip_prefix(&self.kv.prefix)
                    .ok_or_else(|| StoreError::Kv("origin subject outside state bucket".into()))?
                    .to_owned();
                Ok(Some(AuthorityRecord {
                    key,
                    entry: blob_entry(message),
                }))
            }
            Err(error)
                if error.kind()
                    == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound =>
            {
                Ok(None)
            }
            Err(error) => Err(StoreError::Kv(error.to_string())),
        }
    }
}

impl NatsBlobKv<'_> {
    fn authority_filter(&self, key: &str) -> String {
        let filter = if key.starts_with("origin.") && key.split('.').count() == 2 {
            "origin.*".to_owned()
        } else {
            key.split('.').map(|_| "*").collect::<Vec<_>>().join(".")
        };
        format!("{}{filter}", self.kv.prefix)
    }
}

async fn scan_authoritative_entry<IO: AuthorityScan + Sync>(
    io: &IO,
    key: &str,
) -> Result<Option<BlobEntry>, StoreError> {
    for _ in 0..crate::constants::MAX_CAS_RETRIES {
        let before = match io.snapshot(key).await {
            Ok(snapshot) => snapshot,
            Err(StoreError::CasConflict) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut from = 1;
        let mut found = None;
        while from <= before.last_sequence {
            let Some(record) = io.next(key, from).await? else {
                break;
            };
            if record.entry.revision < from {
                return Err(StoreError::Kv(
                    "origin scan sequence did not advance".into(),
                ));
            }
            if record.entry.revision > before.last_sequence {
                break;
            }
            let revision = record.entry.revision;
            if record.key == key {
                found = Some(record.entry);
            }
            if revision == before.last_sequence {
                break;
            }
            from = revision + 1;
            tokio::task::yield_now().await;
        }
        match io.snapshot(key).await {
            Ok(after) if before == after => return Ok(found),
            Ok(_) | Err(StoreError::CasConflict) => tokio::task::yield_now().await,
            Err(error) => return Err(error),
        }
    }
    Err(StoreError::CasConflict)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobManifest {
    #[serde(rename = "g")]
    pub generation: String,
    #[serde(rename = "l")]
    pub length: usize,
    #[serde(rename = "n")]
    pub chunks: u32,
    #[serde(rename = "h")]
    pub digest: String,
}

#[derive(Debug, Clone)]
pub struct GenerationReceipt {
    pub origin: String,
    pub root_key: String,
    pub expected_revision: u64,
    pub generation: String,
    pub chunks: u32,
    pub created_at: i64,
    pub phase: ReceiptPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptPhase {
    Open,
    Sealed,
}

pub fn receipt_key(generation: &str) -> String {
    format!("blob.receipt.{generation}")
}

pub fn chunk_key(generation: &str, index: u32) -> String {
    format!("blob.chunk.{generation}.{index}")
}

const RECEIPT_MAGIC: &[u8] = b"DRCP\x01";

pub fn encode_receipt(receipt: &GenerationReceipt) -> Result<Vec<u8>, StoreError> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    validate_generation(&receipt.generation)?;
    if !crate::store::valid_origin_key(&receipt.origin, &receipt.root_key)
        || receipt.chunks == 0
        || receipt.chunks > MAX_CHUNKS
    {
        return Err(StoreError::Kv(
            "invalid blob receipt identity or chunk count".to_owned(),
        ));
    }
    let origin_length = u32::try_from(receipt.origin.len())
        .map_err(|_| StoreError::Kv("blob receipt origin length overflow".to_owned()))?;
    let selector = if receipt.root_key == crate::store::kv_key(&receipt.origin) {
        0
    } else if receipt.root_key == URL_SAFE_NO_PAD.encode(receipt.origin.as_bytes()) {
        1
    } else {
        return Err(StoreError::Kv(
            "blob receipt origin does not match root key".to_owned(),
        ));
    };
    let mut encoded = RECEIPT_MAGIC.to_vec();
    encoded.extend(origin_length.to_be_bytes());
    encoded.extend(receipt.origin.as_bytes());
    encoded.push(selector);
    encoded.extend(receipt.expected_revision.to_be_bytes());
    for index in (0..32).step_by(2) {
        encoded.push(
            u8::from_str_radix(&receipt.generation[index..index + 2], 16)
                .map_err(|_| StoreError::Kv("invalid blob generation".to_owned()))?,
        );
    }
    encoded.extend(receipt.chunks.to_be_bytes());
    encoded.extend(receipt.created_at.to_be_bytes());
    encoded.push(match receipt.phase {
        ReceiptPhase::Open => 0,
        ReceiptPhase::Sealed => 1,
    });
    Ok(encoded)
}

pub fn decode_receipt(bytes: &[u8]) -> Result<GenerationReceipt, StoreError> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let malformed = || StoreError::Kv("invalid blob receipt encoding".to_owned());
    let data = bytes.strip_prefix(RECEIPT_MAGIC).ok_or_else(malformed)?;
    let length_bytes: [u8; 4] = data
        .get(..4)
        .ok_or_else(malformed)?
        .try_into()
        .map_err(|_| malformed())?;
    let length = usize::try_from(u32::from_be_bytes(length_bytes)).map_err(|_| malformed())?;
    if data
        .len()
        .checked_sub(4)
        .and_then(|n| n.checked_sub(length))
        != Some(38)
    {
        return Err(malformed());
    }
    let origin = std::str::from_utf8(&data[4..4 + length])
        .map_err(|_| malformed())?
        .to_owned();
    let tail = &data[4 + length..];
    let root_key = match tail[0] {
        0 => crate::store::kv_key(&origin),
        1 => URL_SAFE_NO_PAD.encode(origin.as_bytes()),
        _ => return Err(malformed()),
    };
    let phase = match tail[37] {
        0 => ReceiptPhase::Open,
        1 => ReceiptPhase::Sealed,
        _ => return Err(malformed()),
    };
    let receipt = GenerationReceipt {
        origin,
        root_key,
        expected_revision: u64::from_be_bytes(tail[1..9].try_into().map_err(|_| malformed())?),
        generation: tail[9..25].iter().map(|b| format!("{b:02x}")).collect(),
        chunks: u32::from_be_bytes(tail[25..29].try_into().map_err(|_| malformed())?),
        created_at: i64::from_be_bytes(tail[29..37].try_into().map_err(|_| malformed())?),
        phase,
    };
    if !crate::store::valid_origin_key(&receipt.origin, &receipt.root_key)
        || receipt.chunks == 0
        || receipt.chunks > MAX_CHUNKS
    {
        return Err(malformed());
    }
    Ok(receipt)
}

fn validate_generation(generation: &str) -> Result<(), StoreError> {
    if generation.len() != 32
        || !generation
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Kv("invalid blob generation".to_owned()));
    }
    Ok(())
}

pub fn parse_manifest(bytes: &[u8]) -> Result<Option<BlobManifest>, StoreError> {
    if !bytes.starts_with(MAGIC) {
        return Ok(None);
    }
    let data = &bytes[MAGIC.len()..];
    if data.len() != 60 {
        return Err(StoreError::Kv(
            "invalid state blob header length".to_owned(),
        ));
    }
    let manifest = BlobManifest {
        generation: data[..16].iter().map(|b| format!("{b:02x}")).collect(),
        length: usize::try_from(u64::from_be_bytes(data[16..24].try_into().unwrap()))
            .map_err(|_| StoreError::Kv("blob length overflow".to_owned()))?,
        chunks: u32::from_be_bytes(data[24..28].try_into().unwrap()),
        digest: data[28..].iter().map(|b| format!("{b:02x}")).collect(),
    };
    validate_generation(&manifest.generation)?;
    if manifest.chunks < 2
        || manifest.chunks > MAX_CHUNKS
        || manifest.length == 0
        || manifest.digest.len() != 64
        || !manifest
            .digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Kv(
            "invalid state blob manifest bounds".to_owned(),
        ));
    }
    Ok(Some(manifest))
}

pub fn encode_manifest(manifest: &BlobManifest) -> Result<Vec<u8>, StoreError> {
    validate_generation(&manifest.generation)?;
    if manifest.digest.len() != 64
        || !manifest
            .digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(StoreError::Kv("invalid blob digest".to_owned()));
    }
    let mut head = MAGIC.to_vec();
    for index in (0..32).step_by(2) {
        head.push(
            u8::from_str_radix(&manifest.generation[index..index + 2], 16)
                .map_err(|_| StoreError::Kv("invalid blob generation".to_owned()))?,
        );
    }
    head.extend((manifest.length as u64).to_be_bytes());
    head.extend(manifest.chunks.to_be_bytes());
    for index in (0..64).step_by(2) {
        head.push(
            u8::from_str_radix(&manifest.digest[index..index + 2], 16)
                .map_err(|_| StoreError::Kv("invalid blob digest".to_owned()))?,
        );
    }
    parse_manifest(&head)?;
    Ok(head)
}

pub fn metadata_limit(limit: PayloadLimit) -> usize {
    limit.bytes().saturating_mul(8).saturating_add(
        crate::timer_migration::BATCH_SIZE * (4 * crate::validate::ORIGIN_MAX_LEN + 2048),
    )
}

pub fn check_state_budget(state: &OriginState, limit: PayloadLimit) -> Result<(), StoreError> {
    let mut projected = serde_json::to_value(state)?;
    projected
        .as_object_mut()
        .expect("OriginState object")
        .remove("timeout_namespace");
    let ordinary: Vec<_> = state
        .timeouts
        .iter()
        .filter(|t| t.source != crate::protocol::TimeoutSource::Migration)
        .collect();
    projected["timeouts"] = serde_json::to_value(ordinary)?;
    limit.check(&serde_json::to_vec(&projected)?)?;
    let host: Vec<_> = state
        .timeouts
        .iter()
        .filter(|t| t.source == crate::protocol::TimeoutSource::Migration)
        .collect();
    let host_bytes = serde_json::to_vec(&(&state.timeout_namespace, &host))?.len();
    let host_limit = metadata_limit(limit);
    if host.len() > crate::timer_migration::BATCH_SIZE || host_bytes > host_limit {
        return Err(StoreError::PayloadTooLarge {
            size: host_bytes,
            limit: host_limit,
        });
    }
    Ok(())
}

pub async fn save_origin<IO: BlobKv + Sync>(
    io: &IO,
    origin: &str,
    state: &OriginState,
    revision: u64,
    limit: PayloadLimit,
) -> Result<u64, StoreError> {
    let key = crate::store::resolve_origin_key_bounded(io, origin, limit).await?;
    save_at_key(io, &key, origin, state, revision, limit).await
}

pub async fn save_at_key<IO: BlobKv + Sync>(
    io: &IO,
    key: &str,
    origin: &str,
    state: &OriginState,
    revision: u64,
    limit: PayloadLimit,
) -> Result<u64, StoreError> {
    if !crate::store::valid_origin_key(origin, key) || state.origin != origin {
        return Err(StoreError::Kv(
            "state blob origin does not match root key".to_owned(),
        ));
    }
    check_state_budget(state, limit)?;
    let encoded = serde_json::to_vec(state)?;
    if encoded.len() <= limit.bytes() {
        return write_root(io, key, encoded, revision).await;
    }
    if limit.bytes() == 0 {
        return Err(StoreError::PayloadTooLarge {
            size: encoded.len(),
            limit: 0,
        });
    }
    let chunks = encoded.len().div_ceil(limit.bytes());
    if chunks > MAX_CHUNKS as usize {
        return Err(StoreError::PayloadTooLarge {
            size: encoded.len(),
            limit: limit.bytes().saturating_mul(MAX_CHUNKS as usize),
        });
    }
    let generation = format!("{:032x}", rand::random::<u128>());
    let manifest = BlobManifest {
        generation: generation.clone(),
        length: encoded.len(),
        chunks: chunks as u32,
        digest: format!("{:x}", Sha256::digest(&encoded)),
    };
    let head = encode_manifest(&manifest)?;
    limit.check(&head)?;
    let mut receipt = GenerationReceipt {
        origin: origin.to_owned(),
        root_key: key.to_owned(),
        expected_revision: revision,
        generation: generation.clone(),
        chunks: chunks as u32,
        created_at: chrono::Utc::now().timestamp_millis(),
        phase: ReceiptPhase::Open,
    };
    let receipt_bytes = encode_receipt(&receipt)?;
    limit.check(&receipt_bytes)?;
    let receipt_revision = io.create(&receipt_key(&generation), receipt_bytes).await?;
    for (index, chunk) in encoded.chunks(limit.bytes()).enumerate() {
        io.create(&chunk_key(&generation, index as u32), chunk.to_vec())
            .await?;
    }
    receipt.phase = ReceiptPhase::Sealed;
    io.update(
        &receipt_key(&generation),
        encode_receipt(&receipt)?,
        receipt_revision,
    )
    .await?;
    // The receipt survives ambiguous commits and failures before the root CAS.
    write_root(io, key, head, revision).await
}

async fn write_root<IO: BlobKv>(
    io: &IO,
    key: &str,
    value: Vec<u8>,
    revision: u64,
) -> Result<u64, StoreError> {
    if revision == 0 {
        io.create(key, value).await
    } else {
        io.update(key, value, revision).await
    }
}

pub async fn load_origin<IO: BlobKv + Sync>(
    io: &IO,
    origin: &str,
    limit: PayloadLimit,
) -> Result<Option<(OriginState, u64)>, StoreError> {
    let key = crate::store::resolve_origin_key_bounded(io, origin, limit).await?;
    load_at_key(io, &key, Some(origin), limit).await
}

pub async fn load_at_key<IO: BlobKv + Sync>(
    io: &IO,
    key: &str,
    expected_origin: Option<&str>,
    limit: PayloadLimit,
) -> Result<Option<(OriginState, u64)>, StoreError> {
    for _ in 0..crate::constants::MAX_CAS_RETRIES {
        let Some(root) = io.authoritative_entry_bounded(key, limit).await? else {
            return Ok(None);
        };
        if root.deleted || root.value.is_empty() {
            return Ok(expected_origin.map(|origin| (OriginState::new(origin), root.revision)));
        }
        let Some(manifest) = parse_manifest(&root.value)? else {
            let mut state: OriginState = serde_json::from_slice(&root.value)?;
            if expected_origin.is_some_and(|origin| state.origin != origin) {
                return Err(StoreError::Kv("legacy state origin mismatch".to_owned()));
            }
            if !crate::store::valid_origin_key(&state.origin, key) {
                return Err(StoreError::Kv(
                    "origin state does not match physical key".to_owned(),
                ));
            }
            state.retry_ttl = crate::protocol::TASK_RETRY_TTL;
            return Ok(Some((state, root.revision)));
        };
        let mut encoded = Vec::new();
        let mut missing = false;
        let mut chunk_size = None;
        let mut invalid = false;
        for index in 0..manifest.chunks {
            let entry = io
                .authoritative_entry_bounded(&chunk_key(&manifest.generation, index), limit)
                .await?;
            match entry {
                Some(entry)
                    if !entry.deleted
                        && !entry.value.is_empty()
                        && entry.value.len() <= limit.bytes() =>
                {
                    let size = *chunk_size.get_or_insert(entry.value.len());
                    let physical = PayloadLimit::from_max_payload(size.saturating_add(256));
                    if manifest.length
                        > size
                            .saturating_add(metadata_limit(physical))
                            .saturating_add(128)
                        || manifest.length.div_ceil(size) != manifest.chunks as usize
                        || (index + 1 < manifest.chunks && entry.value.len() != size)
                    {
                        invalid = true;
                        break;
                    }
                    if encoded.len().saturating_add(entry.value.len()) > manifest.length {
                        invalid = true;
                        break;
                    }
                    encoded.extend(entry.value);
                }
                _ => {
                    missing = true;
                    break;
                }
            }
        }
        let current = io.authoritative_entry_bounded(key, limit).await?;
        if current.as_ref().map(|e| e.revision) != Some(root.revision) {
            continue;
        }
        if invalid
            || missing
            || encoded.len() != manifest.length
            || format!("{:x}", Sha256::digest(&encoded)) != manifest.digest
        {
            return Err(StoreError::Kv(
                "incomplete or corrupted state blob".to_owned(),
            ));
        }
        let mut state: OriginState = serde_json::from_slice(&encoded)?;
        if expected_origin.is_some_and(|origin| state.origin != origin) {
            return Err(StoreError::Kv("state blob origin mismatch".to_owned()));
        }
        if !crate::store::valid_origin_key(&state.origin, key) {
            return Err(StoreError::Kv(
                "origin state does not match physical key".to_owned(),
            ));
        }
        let physical = PayloadLimit::from_max_payload(chunk_size.unwrap().saturating_add(256));
        check_state_budget(&state, physical)?;
        state.retry_ttl = crate::protocol::TASK_RETRY_TTL;
        return Ok(Some((state, root.revision)));
    }
    Err(StoreError::CasConflict)
}

#[cfg(test)]
mod authority_scan_tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct ScriptedScan {
        snapshots: Mutex<VecDeque<Result<AuthoritySnapshot, StoreError>>>,
        records: Mutex<VecDeque<Option<AuthorityRecord>>>,
    }

    impl AuthorityScan for ScriptedScan {
        async fn snapshot(&self, _: &str) -> Result<AuthoritySnapshot, StoreError> {
            self.snapshots
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected snapshot")
        }

        async fn next(&self, _: &str, from: u64) -> Result<Option<AuthorityRecord>, StoreError> {
            let record = self
                .records
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected page");
            if let Some(record) = &record {
                assert!(record.entry.revision >= from);
            }
            Ok(record)
        }
    }

    fn snapshot(created: i128, last_sequence: u64) -> Result<AuthoritySnapshot, StoreError> {
        Ok(AuthoritySnapshot {
            created,
            last_sequence,
            leader: None,
            single_revision: true,
        })
    }

    fn record(key: &str, revision: u64) -> Option<AuthorityRecord> {
        Some(AuthorityRecord {
            key: key.into(),
            entry: BlobEntry {
                value: revision.to_be_bytes().to_vec(),
                revision,
                deleted: false,
            },
        })
    }

    #[tokio::test]
    async fn history_one_replacement_cannot_turn_a_skipped_head_into_absence() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(VecDeque::from([
                snapshot(1, 3),
                snapshot(1, 4),
                snapshot(1, 4),
                snapshot(1, 4),
            ])),
            records: Mutex::new(VecDeque::from([
                record("other", 3),
                record("other", 3),
                record("target", 4),
            ])),
        };
        let found = scan_authoritative_entry(&scan, "target")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.revision, 4);
        assert!(scan.snapshots.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_positive_head_is_retried_if_replaced_during_the_scan() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(VecDeque::from([
                snapshot(1, 1),
                snapshot(1, 2),
                snapshot(1, 2),
                snapshot(1, 2),
            ])),
            records: Mutex::new(VecDeque::from([record("target", 1), record("target", 2)])),
        };
        let found = scan_authoritative_entry(&scan, "target")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.revision, 2);
    }

    #[tokio::test]
    async fn recreating_a_stream_with_the_same_sequence_retries_the_scan() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(VecDeque::from([
                snapshot(1, 1),
                snapshot(2, 1),
                snapshot(2, 1),
                snapshot(2, 1),
            ])),
            records: Mutex::new(VecDeque::from([record("target", 1), record("other", 1)])),
        };
        assert!(scan_authoritative_entry(&scan, "target")
            .await
            .unwrap()
            .is_none());
        assert!(scan.snapshots.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_stable_scan_traverses_more_than_one_hundred_twenty_eight_heads() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(VecDeque::from([snapshot(1, 300), snapshot(1, 300)])),
            records: Mutex::new(
                (1..=300)
                    .map(|revision| {
                        record(if revision == 299 { "target" } else { "other" }, revision)
                    })
                    .collect(),
            ),
        };
        let found = scan_authoritative_entry(&scan, "target")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.revision, 299);
        assert!(scan.records.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn continuously_changing_streams_fail_closed_after_bounded_retries() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(
                (0..crate::constants::MAX_CAS_RETRIES * 2)
                    .map(|sequence| snapshot(1, sequence as u64))
                    .collect(),
            ),
            records: Mutex::new(
                (1..crate::constants::MAX_CAS_RETRIES)
                    .map(|_| None)
                    .collect(),
            ),
        };
        assert!(matches!(
            scan_authoritative_entry(&scan, "target").await,
            Err(StoreError::CasConflict)
        ));
    }

    #[tokio::test]
    async fn leaderless_snapshots_never_establish_absence() {
        let scan = ScriptedScan {
            snapshots: Mutex::new(
                (0..crate::constants::MAX_CAS_RETRIES)
                    .map(|_| Err(StoreError::CasConflict))
                    .collect(),
            ),
            records: Mutex::new(VecDeque::new()),
        };
        assert!(matches!(
            scan_authoritative_entry(&scan, "target").await,
            Err(StoreError::CasConflict)
        ));
        assert!(scan.snapshots.lock().unwrap().is_empty());
    }

    #[tokio::test]
    #[ignore = "requires Docker"]
    async fn unrelated_metadata_appends_do_not_invalidate_legacy_origin_authority(
    ) -> anyhow::Result<()> {
        use testcontainers::{
            core::{IntoContainerPort, WaitFor},
            GenericImage, ImageExt,
        };
        use trogon_nats::test_support::{published_port, start_tied};

        struct MetadataWriter<'a>(NatsBlobKv<'a>);
        impl AuthorityScan for MetadataWriter<'_> {
            async fn snapshot(&self, key: &str) -> Result<AuthoritySnapshot, StoreError> {
                self.0.snapshot(key).await
            }

            async fn next(
                &self,
                key: &str,
                from: u64,
            ) -> Result<Option<AuthorityRecord>, StoreError> {
                for metadata in ["clock.probe", "blob.receipt.test"] {
                    self.0
                        .kv
                        .put(metadata, "metadata".into())
                        .await
                        .map_err(|error| StoreError::Kv(error.to_string()))?;
                }
                self.0.next(key, from).await
            }
        }

        let container = start_tied(|| {
            GenericImage::new("nats", "2.14.6")
                .with_exposed_port(4222.tcp())
                .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
                .with_cmd(["-js"])
        })
        .await?;
        let port = published_port(&container, 4222).await;
        let address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&address).await;
        let client = async_nats::connect(address).await?;
        let jetstream = async_nats::jetstream::new(client);
        let kv = crate::stream::ensure_kv(&jetstream).await?;
        kv.put("first", "first".into()).await?;
        let target_revision = kv.put("target", "target".into()).await?;
        let scan = MetadataWriter(NatsBlobKv { kv: &kv });
        let before = scan.snapshot("target").await?;
        assert!(before.single_revision);
        assert_eq!(before.last_sequence, target_revision);

        let found = scan_authoritative_entry(&scan, "target").await?.unwrap();
        assert_eq!(found.revision, target_revision);
        assert!(scan_authoritative_entry(&scan, "missing").await?.is_none());
        assert_eq!(before, scan.snapshot("target").await?);

        let replacement_revision = kv.put("target", "replacement".into()).await?;
        let replaced = scan.snapshot("target").await?;
        assert_ne!(before, replaced);
        assert_eq!(replaced.last_sequence, replacement_revision);

        jetstream
            .create_stream(async_nats::jetstream::stream::Config {
                name: "KV_HISTORY".into(),
                subjects: vec!["$KV.HISTORY.>".into()],
                max_messages_per_subject: 2,
                allow_direct: true,
                ..Default::default()
            })
            .await?;
        let history = jetstream.get_key_value("HISTORY").await?;
        let original = history.put("target", "original".into()).await?;
        history.put("other", "other".into()).await?;
        let history_scan = NatsBlobKv { kv: &history };
        let before = history_scan.snapshot("target").await?;
        assert!(!before.single_revision);
        let replacement = history.put("target", "replacement".into()).await?;
        history.stream.delete_message(replacement).await?;
        let after = history_scan.snapshot("target").await?;
        assert_ne!(before, after);
        assert_eq!(after.last_sequence, replacement);
        let remaining = history
            .stream
            .get_last_raw_message_by_subject(&format!("{}target", history.prefix))
            .await?;
        assert_eq!(remaining.sequence, original);
        Ok(())
    }
}
