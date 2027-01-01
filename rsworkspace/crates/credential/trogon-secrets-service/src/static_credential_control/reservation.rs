use std::fmt;
use std::future::Future;

use async_nats::jetstream::{self, kv};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{
    JetStreamStore, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, ensure_bucket, ensure_stream,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{StreamAppend, StreamPosition, StreamRead};

use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId;
use trogonai_connections_proto::control::v1alpha1::ControlRequestRecord;
use trogonai_credential_broker_proto::material::v1alpha1::StaticCandidateReservation;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

use super::{PrivateMaterialCommitment, StaticAction};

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

pub(super) fn candidate_secret_ref() -> Result<SecretRef, StaticReservationStoreError> {
    let mut id = [0u8; 32];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| StaticReservationStoreError::Unavailable)?;
    Ok(SecretRef {
        id: URL_SAFE_NO_PAD.encode(id),
    })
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

pub(super) struct ReservationProof {
    pub(super) reservation: StaticCandidateReservation,
    pub(super) commitment: PrivateMaterialCommitment,
    legacy: Option<(ControlRequestRecord, ReservationState)>,
}

impl ReservationProof {
    pub(super) const fn new(reservation: StaticCandidateReservation, commitment: PrivateMaterialCommitment) -> Self {
        Self {
            reservation,
            commitment,
            legacy: None,
        }
    }

    pub(super) const fn is_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    fn encode(&self) -> Result<Vec<u8>, StaticReservationStoreError> {
        let stored = StoredStaticReservation {
            format_version: PROOF_FORMAT_VERSION,
            reservation: self.reservation.encode_to_vec(),
            commitment_key_id: self.commitment.key_id,
            commitment: self.commitment.mac.to_vec(),
            receipt: None,
            state: None,
        };
        serde_json::to_vec(&stored).map_err(|_| StaticReservationStoreError::Codec)
    }

    fn decode(bytes: &[u8]) -> Result<Self, StaticReservationStoreError> {
        let stored: StoredStaticReservation =
            serde_json::from_slice(bytes).map_err(|_| StaticReservationStoreError::Codec)?;
        let legacy = match (stored.format_version, stored.receipt, stored.state) {
            (LEGACY_FORMAT_VERSION, Some(receipt), Some(state)) => Some((
                ControlRequestRecord::decode_from_slice(&receipt).map_err(|_| StaticReservationStoreError::Codec)?,
                state,
            )),
            (PROOF_FORMAT_VERSION, None, None) => None,
            _ => return Err(StaticReservationStoreError::Codec),
        };
        Ok(Self {
            reservation: StaticCandidateReservation::decode_from_slice(&stored.reservation)
                .map_err(|_| StaticReservationStoreError::Codec)?,
            commitment: PrivateMaterialCommitment {
                key_id: stored.commitment_key_id,
                mac: stored
                    .commitment
                    .try_into()
                    .map_err(|_| StaticReservationStoreError::Codec)?,
            },
            legacy,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct StoredStaticReservation {
    format_version: u8,
    reservation: Vec<u8>,
    commitment_key_id: u32,
    commitment: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<ReservationState>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReservationRecord {
    pub reservation: StaticCandidateReservation,
    pub receipt: ControlRequestRecord,
    pub state: ReservationState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReservationEntry {
    pub revision: StreamPosition,
    pub record: ReservationRecord,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReservationClaim {
    Claimed(Box<ReservationEntry>),
    NotClaimed(Box<ReservationEntry>),
}

/// Create-only private proof storage and the separate authoritative event stream.
pub trait StaticReservationStore: Send + Sync + Clone + 'static {
    type History: StreamRead<str> + StreamAppend<str>;

    fn history(&self) -> &Self::History;

    fn create(&self, key: &str, value: Vec<u8>)
    -> impl Future<Output = Result<(), StaticReservationStoreError>> + Send;

    fn load(&self, key: &str) -> impl Future<Output = Result<Option<Vec<u8>>, StaticReservationStoreError>> + Send;
}

#[derive(Clone)]
pub struct JetStreamStaticReservationStore {
    bucket: kv::Store,
    history: JetStreamStore<StaticReservationSubjects>,
}

impl JetStreamStaticReservationStore {
    /// All legacy writers must stop before opening this store. Legacy records are
    /// imported into the journal on authenticated replay and are never rewritten.
    pub async fn open(jetstream: &jetstream::Context) -> Result<Self, StaticReservationStoreError> {
        let bucket = jetstream
            .get_key_value(STATIC_RESERVATION_BUCKET)
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        let scope =
            SubjectScope::new(STATIC_RESERVATION_SUBJECT).map_err(|_| StaticReservationStoreError::InvalidKey)?;
        let events = ensure_stream(
            jetstream,
            jetstream::stream::Config {
                name: STATIC_RESERVATION_STREAM.to_owned(),
                subjects: vec![format!("{STATIC_RESERVATION_SUBJECT}.>")],
                discard: jetstream::stream::DiscardPolicy::New,
                deny_delete: true,
                deny_purge: true,
                allow_atomic_publish: true,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| StaticReservationStoreError::Unavailable)?;
        require_protected_history(&events.cached_info().config)
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        let snapshots = ensure_bucket(
            jetstream,
            kv::Config {
                bucket: STATIC_RESERVATION_SNAPSHOTS.to_owned(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| StaticReservationStoreError::Unavailable)?;
        Ok(Self {
            bucket,
            history: JetStreamStore::builder(jetstream.clone(), events, snapshots)
                .with_subject_resolver(StaticReservationSubjects(scope)),
        })
    }
}

#[derive(Clone, Debug)]
pub struct StaticReservationSubjects(SubjectScope);

impl StreamSubjectResolver<str> for StaticReservationSubjects {
    type Error = StaticReservationStoreError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{}{stream_id}", self.0.as_prefix()))
            .map_err(|_| StaticReservationStoreError::InvalidKey)?;
        let current_position = subject_current_position(stream, &subject)
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

impl StaticReservationStore for JetStreamStaticReservationStore {
    type History = JetStreamStore<StaticReservationSubjects>;

    fn history(&self) -> &Self::History {
        &self.history
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<(), StaticReservationStoreError> {
        match self
            .bucket
            .create(format!("{PRIVATE_PROOF_PREFIX}{key}"), value.into())
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => Ok(()),
            Err(error) if error.kind() == kv::CreateErrorKind::InvalidKey => {
                Err(StaticReservationStoreError::InvalidKey)
            }
            Err(_) => Err(StaticReservationStoreError::Unavailable),
        }
    }

    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, StaticReservationStoreError> {
        let entry = self
            .bucket
            .entry(format!("{PRIVATE_PROOF_PREFIX}{key}"))
            .await
            .map_err(|_| StaticReservationStoreError::Unavailable)?;
        Ok(entry
            .filter(|entry| entry.operation == kv::Operation::Put)
            .map(|entry| entry.value.to_vec()))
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

mod constants;
mod ledger;
mod lifecycle;
pub use constants::STATIC_RESERVATION_BUCKET;
use constants::{
    CONNECTION_DOMAIN, LEGACY_FORMAT_VERSION, OPERATION_DOMAIN, PRIVATE_PROOF_PREFIX, PROOF_FORMAT_VERSION,
    STATIC_RESERVATION_SNAPSHOTS, STATIC_RESERVATION_STREAM, STATIC_RESERVATION_SUBJECT, STORAGE_KEY_DOMAIN,
};
pub use ledger::StaticReservationLedger;
