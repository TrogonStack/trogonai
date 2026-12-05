use std::fmt;
use std::future::Future;

use async_nats::jetstream::{self, kv};
use aws_lc_rs::hmac;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use trogonai_proto::connections::control::v1alpha1::ControlRequestRecord;
use trogonai_proto::connections::types::v1alpha1::PrincipalId;
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::secrets::broker::material::v1alpha1::StaticCandidateReservation;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::{PrivateMaterialCommitment, PrivateMaterialCommitmentKey, StaticAction};

/// Operator-managed bucket for accepted static-control requests and candidate
/// reservations. The service never creates it and never stores material here.
pub const STATIC_RESERVATION_BUCKET: &str = "SECRETS_STATIC_CREDENTIAL_RESERVATIONS";

const RESERVATION_FORMAT_VERSION: u8 = 1;
const STORAGE_KEY_DOMAIN: &[u8] = b"trogonai/secrets/static-control-request/v1";
const CANDIDATE_DOMAIN: &[u8] = b"trogonai/secrets/static-candidate/v1";
const CONNECTION_DOMAIN: &[u8] = b"trogonai/secrets/static-connection/v1";
const OPERATION_DOMAIN: &[u8] = b"trogonai/secrets/static-operation/v1";

/// The idempotency coordinates of one static-control request.
#[derive(Clone, PartialEq)]
pub struct StaticReservationKey {
    tenant_id: NodeId,
    operator_id: PrincipalId,
    project_id: String,
    action: u8,
    request_id: String,
}

impl StaticReservationKey {
    pub fn new(
        tenant_id: NodeId,
        operator_id: PrincipalId,
        project_id: impl Into<String>,
        action: &StaticAction,
        request_id: impl Into<String>,
    ) -> Self {
        Self {
            tenant_id,
            operator_id,
            project_id: project_id.into(),
            action: action.tag(),
            request_id: request_id.into(),
        }
    }

    /// The KV key is a digest, not a readable concatenation of tenant,
    /// operator, project and request identifiers.
    pub fn storage_key(&self) -> String {
        let mut digest = Sha256::new();
        put(&mut digest, STORAGE_KEY_DOMAIN);
        put(&mut digest, &self.canonical());
        URL_SAFE_NO_PAD.encode(digest.finalize())
    }

    /// One candidate per accepted request. The keyed derivation keeps the
    /// candidate private and makes a retry after a lost response land on the
    /// same reservation.
    pub fn candidate_secret_ref(&self, key: &PrivateMaterialCommitmentKey) -> SecretRef {
        let mut data = Vec::new();
        put_vec(&mut data, CANDIDATE_DOMAIN);
        put_vec(&mut data, &self.canonical());
        let key = hmac::Key::new(hmac::HMAC_SHA256, key.bytes_for_derivation());
        SecretRef {
            id: URL_SAFE_NO_PAD.encode(hmac::sign(&key, &data).as_ref()),
        }
    }

    pub fn connection_id(&self) -> String {
        let mut digest = Sha256::new();
        put(&mut digest, CONNECTION_DOMAIN);
        put(&mut digest, &self.canonical());
        URL_SAFE_NO_PAD.encode(digest.finalize())
    }

    pub fn operation_id(&self) -> String {
        let mut digest = Sha256::new();
        put(&mut digest, OPERATION_DOMAIN);
        put(&mut digest, &self.canonical());
        URL_SAFE_NO_PAD.encode(digest.finalize())
    }

    fn canonical(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_vec(&mut out, self.tenant_id.value.as_bytes());
        put_vec(&mut out, self.operator_id.value.as_bytes());
        put_vec(&mut out, self.project_id.as_bytes());
        put_vec(&mut out, &[self.action]);
        put_vec(&mut out, self.request_id.as_bytes());
        out
    }
}

impl fmt::Debug for StaticReservationKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StaticReservationKey")
            .field("tenant_id", &self.tenant_id)
            .field("operator_id", &self.operator_id)
            .field("project_id", &self.project_id)
            .field("action", &self.action)
            .field("request_id", &self.request_id)
            .finish()
    }
}

fn put(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_be_bytes());
    digest.update(bytes);
}

fn put_vec(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(bytes);
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ReservationState {
    Accepted,
    InProgress { owner: Vec<u8>, expires_at: i64 },
    Settled,
}

/// The decoded private reservation record.
#[derive(Clone, Debug, PartialEq)]
pub struct ReservationRecord {
    pub reservation: StaticCandidateReservation,
    pub commitment: PrivateMaterialCommitment,
    pub receipt: ControlRequestRecord,
    pub state: ReservationState,
}

impl ReservationRecord {
    pub fn new(
        reservation: StaticCandidateReservation,
        commitment: PrivateMaterialCommitment,
        receipt: ControlRequestRecord,
    ) -> Self {
        Self {
            reservation,
            commitment,
            receipt,
            state: ReservationState::Accepted,
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, StaticReservationStoreError> {
        let stored = StoredStaticReservation {
            format_version: RESERVATION_FORMAT_VERSION,
            reservation: self.reservation.encode_to_vec(),
            commitment_key_id: self.commitment.key_id,
            commitment: self.commitment.mac.to_vec(),
            receipt: self.receipt.encode_to_vec(),
            state: self.state.clone(),
        };
        serde_json::to_vec(&stored).map_err(|_| StaticReservationStoreError::Codec)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StaticReservationStoreError> {
        let stored: StoredStaticReservation =
            serde_json::from_slice(bytes).map_err(|_| StaticReservationStoreError::Codec)?;
        if stored.format_version != RESERVATION_FORMAT_VERSION || stored.commitment.len() != 32 {
            return Err(StaticReservationStoreError::Codec);
        }
        let mut mac = [0u8; 32];
        mac.copy_from_slice(&stored.commitment);
        Ok(Self {
            reservation: StaticCandidateReservation::decode_from_slice(&stored.reservation)
                .map_err(|_| StaticReservationStoreError::Codec)?,
            commitment: PrivateMaterialCommitment {
                key_id: stored.commitment_key_id,
                mac,
            },
            receipt: ControlRequestRecord::decode_from_slice(&stored.receipt)
                .map_err(|_| StaticReservationStoreError::Codec)?,
            state: stored.state,
        })
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredStaticReservation {
    pub format_version: u8,
    pub reservation: Vec<u8>,
    pub commitment_key_id: u32,
    pub commitment: Vec<u8>,
    pub receipt: Vec<u8>,
    pub state: ReservationState,
}

impl fmt::Debug for StoredStaticReservation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredStaticReservation")
            .field("format_version", &self.format_version)
            .field("reservation", &"[PRIVATE]")
            .field("commitment_key_id", &self.commitment_key_id)
            .field("commitment", &"[REDACTED]")
            .field("receipt", &"[PRIVATE]")
            .field("state", &self.state)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReservationEntry {
    pub revision: u64,
    pub record: ReservationRecord,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReservationAdmission {
    Created,
    Existing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReservationClaim {
    Claimed(Box<ReservationEntry>),
    Busy,
    Settled,
}

/// Atomic KV operations used by the reservation state machine.
pub trait StaticReservationStore: Send + Sync + Clone + 'static {
    fn create(
        &self,
        key: &str,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<bool, StaticReservationStoreError>> + Send;

    fn load(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<(u64, Vec<u8>)>, StaticReservationStoreError>> + Send;

    fn compare_and_swap(
        &self,
        key: &str,
        value: Vec<u8>,
        revision: u64,
    ) -> impl Future<Output = Result<bool, StaticReservationStoreError>> + Send;
}

#[derive(Clone, Debug)]
pub struct JetStreamStaticReservationStore {
    bucket: kv::Store,
    prefix: String,
}

impl JetStreamStaticReservationStore {
    pub fn from_bucket(bucket: kv::Store) -> Self {
        Self {
            bucket,
            prefix: "static-control.".to_owned(),
        }
    }

    /// Opens the operator-managed reservation bucket. The service never
    /// creates it and never places this bucket in the rebuildable projection
    /// set.
    pub async fn open(jetstream: &jetstream::Context) -> Result<Self, StaticReservationStoreError> {
        let bucket = jetstream
            .get_key_value(STATIC_RESERVATION_BUCKET)
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        Ok(Self::from_bucket(bucket))
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }
}

impl StaticReservationStore for JetStreamStaticReservationStore {
    async fn create(&self, key: &str, value: Vec<u8>) -> Result<bool, StaticReservationStoreError> {
        match self.bucket.create(self.key(key), value.into()).await {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(false),
            Err(error) if error.kind() == kv::CreateErrorKind::InvalidKey => {
                Err(StaticReservationStoreError::InvalidKey)
            }
            Err(_) => Err(StaticReservationStoreError::Unavailable),
        }
    }

    async fn load(&self, key: &str) -> Result<Option<(u64, Vec<u8>)>, StaticReservationStoreError> {
        let Some(entry) = self
            .bucket
            .entry(self.key(key))
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?
        else {
            return Ok(None);
        };
        if matches!(entry.operation, kv::Operation::Delete | kv::Operation::Purge) {
            return Ok(None);
        }
        Ok(Some((entry.revision, entry.value.to_vec())))
    }

    async fn compare_and_swap(
        &self,
        key: &str,
        value: Vec<u8>,
        revision: u64,
    ) -> Result<bool, StaticReservationStoreError> {
        match self.bucket.update(self.key(key), value.into(), revision).await {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) if error.kind() == kv::UpdateErrorKind::InvalidKey => {
                Err(StaticReservationStoreError::InvalidKey)
            }
            Err(_) => Err(StaticReservationStoreError::Unavailable),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticReservationStoreError {
    #[error("the static reservation store is unavailable")]
    Unavailable,
    #[error("the static reservation key is invalid")]
    InvalidKey,
    #[error("the static reservation record is malformed")]
    Codec,
}

/// The reservation state machine over an atomic KV store.
#[derive(Clone)]
pub struct StaticReservationLedger<S> {
    store: S,
}

impl<S> StaticReservationLedger<S>
where
    S: StaticReservationStore,
{
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub async fn reserve(
        &self,
        key: &StaticReservationKey,
        record: &ReservationRecord,
    ) -> Result<(ReservationAdmission, ReservationEntry), StaticReservationStoreError> {
        let storage_key = key.storage_key();
        let created = self.store.create(&storage_key, record.encode()?).await?;
        let (revision, value) = self
            .store
            .load(&storage_key)
            .await?
            .ok_or(StaticReservationStoreError::Unavailable)?;
        let stored = ReservationRecord::decode(&value)?;
        Ok((
            if created {
                ReservationAdmission::Created
            } else {
                ReservationAdmission::Existing
            },
            ReservationEntry {
                revision,
                record: stored,
            },
        ))
    }

    pub async fn claim(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        now_seconds: i64,
        lease_seconds: i64,
    ) -> Result<ReservationClaim, StaticReservationStoreError> {
        if entry.record.state == ReservationState::Settled {
            return Ok(ReservationClaim::Settled);
        }
        if let ReservationState::InProgress {
            owner: current,
            expires_at,
        } = &entry.record.state
            && current != owner
            && *expires_at > now_seconds
        {
            return Ok(ReservationClaim::Busy);
        }
        let mut next = entry.record.clone();
        next.state = ReservationState::InProgress {
            owner: owner.to_vec(),
            expires_at: now_seconds.saturating_add(lease_seconds),
        };
        if self
            .store
            .compare_and_swap(&key.storage_key(), next.encode()?, entry.revision)
            .await?
        {
            Ok(ReservationClaim::Claimed(Box::new(ReservationEntry {
                revision: entry.revision.saturating_add(1),
                record: next,
            })))
        } else {
            Ok(ReservationClaim::Busy)
        }
    }

    pub async fn release(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticReservationStoreError> {
        self.update(key, entry, owner, receipt, ReservationState::Accepted)
            .await
    }

    pub async fn settle(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticReservationStoreError> {
        self.update(key, entry, owner, receipt, ReservationState::Settled).await
    }

    async fn update(
        &self,
        key: &StaticReservationKey,
        entry: &ReservationEntry,
        owner: &[u8],
        receipt: ControlRequestRecord,
        state: ReservationState,
    ) -> Result<(), StaticReservationStoreError> {
        if let ReservationState::InProgress { owner: current, .. } = &entry.record.state
            && current != owner
        {
            return Err(StaticReservationStoreError::Unavailable);
        }
        let mut next = entry.record.clone();
        next.receipt = receipt;
        next.state = state;
        if self
            .store
            .compare_and_swap(&key.storage_key(), next.encode()?, entry.revision)
            .await?
        {
            Ok(())
        } else {
            Err(StaticReservationStoreError::Unavailable)
        }
    }
}
