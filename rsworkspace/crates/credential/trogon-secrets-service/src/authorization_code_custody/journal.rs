//! Durable one-shot exchange claims.
//!
//! The journal is keyed by the attempt id, so a second exchange under one
//! attempt cannot create a second claim. The first acknowledged `create` is
//! the only place a [`DurableExchangeClaim`] is minted; every later settlement
//! is a compare-and-set update on that same record. A caller that finds an
//! existing record never receives a send right.

use std::future::Future;
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::Enumeration as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ProjectResourceParent,
};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::credentials::v1alpha1::{TokenBundle, TokenEndpointError};
use trogonai_proto::secrets::exchange::v1alpha1::ExchangeFailureReason;
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::ports::{
    ClaimOutcome, DurableExchangeClaim, ExchangeClaim, ExchangeJournal, ExchangeOperationId, ExchangeRecord,
    RecordedExchangeFailure, StagedAuthorizationCode,
};

/// The operator-managed bucket holding exchange claims. It is never created by
/// the service.
pub const EXCHANGE_JOURNAL_BUCKET: &str = "SECRETS_AUTHORIZATION_CODE_EXCHANGES";

/// The shortest bucket `max_age` accepted. Attempts live ten minutes; an hour
/// leaves room for reconciliation and operator inspection.
pub const EXCHANGE_JOURNAL_MIN_MAX_AGE: Duration = Duration::from_secs(3600);

const SETTLE_ATTEMPTS: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalStoreError {
    #[error("the exchange journal is unavailable")]
    Unavailable,
    #[error("the exchange claim already exists")]
    AlreadyExists,
    #[error("the exchange journal key or value is invalid")]
    Invalid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredExchangeJournalEntry {
    pub revision: u64,
    pub value: Vec<u8>,
}

/// The storage port for [`StoreExchangeJournal`]. `create` is the atomic
/// one-shot claim; `update` is a compare-and-set on the revision `read`
/// returned.
pub trait ExchangeJournalStore: Send + Sync + Clone + 'static {
    fn create(&self, key: &str, value: Vec<u8>) -> impl Future<Output = Result<(), JournalStoreError>> + Send;

    fn read(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<StoredExchangeJournalEntry>, JournalStoreError>> + Send;

    fn update(
        &self,
        key: &str,
        value: Vec<u8>,
        revision: u64,
    ) -> impl Future<Output = Result<bool, JournalStoreError>> + Send;
}

/// An [`ExchangeJournal`] over an atomic key/value store.
#[derive(Clone)]
pub struct StoreExchangeJournal<S> {
    store: S,
}

impl<S> StoreExchangeJournal<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

impl<S> StoreExchangeJournal<S>
where
    S: ExchangeJournalStore,
{
    fn key(attempt_ref: &AuthorizationAttemptRef) -> Result<String, JournalStoreError> {
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .map(|attempt_id| attempt_id.value.as_str())
            .ok_or(JournalStoreError::Invalid)?;
        let project_id = attempt_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .map(|project_id| project_id.value.as_str())
            .ok_or(JournalStoreError::Invalid)?;
        let mut digest = Sha256::new();
        digest.update(project_id.as_bytes());
        digest.update([0]);
        digest.update(attempt_id.as_bytes());
        Ok(URL_SAFE_NO_PAD.encode(digest.finalize()))
    }

    async fn load_entry(
        &self,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<(ExchangeRecord, u64)>, JournalStoreError> {
        let key = Self::key(attempt_ref)?;
        let Some(entry) = self.store.read(&key).await? else {
            return Ok(None);
        };
        let record = decode(&entry.value)?;
        if &record.claim().attempt_ref != attempt_ref {
            return Err(JournalStoreError::Invalid);
        }
        Ok(Some((record, entry.revision)))
    }

    async fn settle(
        &self,
        claim: &ExchangeClaim,
        update: impl Fn(ExchangeRecord) -> ExchangeRecord,
    ) -> Result<(), JournalStoreError> {
        let key = Self::key(&claim.attempt_ref)?;
        for _ in 0..SETTLE_ATTEMPTS {
            let Some((record, revision)) = self.load_entry(&claim.attempt_ref).await? else {
                return Err(JournalStoreError::Unavailable);
            };
            if record.claim().operation_id != claim.operation_id {
                return Err(JournalStoreError::Unavailable);
            }
            if matches!(record, ExchangeRecord::Staged { .. } | ExchangeRecord::Failed { .. }) {
                return Ok(());
            }
            let next = update(record);
            if next.claim() != claim {
                return Err(JournalStoreError::Invalid);
            }
            let stored = StoredExchangeRecord::from_record(&next)?;
            let value = encode(&stored)?;
            if self.store.update(&key, value, revision).await? {
                return Ok(());
            }
        }
        Err(JournalStoreError::Unavailable)
    }
}

impl<S> ExchangeJournal for StoreExchangeJournal<S>
where
    S: ExchangeJournalStore,
{
    type Error = JournalStoreError;

    async fn claim(&self, claim: ExchangeClaim) -> Result<ClaimOutcome, Self::Error> {
        let key = Self::key(&claim.attempt_ref)?;
        let record = ExchangeRecord::Pending { claim: claim.clone() };
        let stored = StoredExchangeRecord::from_record(&record)?;
        let value = encode(&stored)?;
        match self.store.create(&key, value).await {
            Ok(()) => Ok(ClaimOutcome::Claimed(DurableExchangeClaim::from_durable_append(claim))),
            Err(JournalStoreError::AlreadyExists) => {
                let existing = self
                    .load_entry(&claim.attempt_ref)
                    .await?
                    .map(|(record, _)| record)
                    .ok_or(JournalStoreError::Unavailable)?;
                Ok(ClaimOutcome::Existing(existing))
            }
            Err(error) => Err(error),
        }
    }

    async fn record_outcome_unknown(&self, claim: &ExchangeClaim) -> Result<(), Self::Error> {
        self.settle(claim, |record| match record {
            ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => {
                ExchangeRecord::OutcomeUnknown { claim }
            }
            other => other,
        })
        .await
    }

    async fn record_staged(&self, claim: &ExchangeClaim, staged: StagedAuthorizationCode) -> Result<(), Self::Error> {
        self.settle(claim, move |record| match record {
            ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => ExchangeRecord::Staged {
                claim,
                staged: staged.clone(),
            },
            other => other,
        })
        .await
    }

    async fn record_failed(&self, claim: &ExchangeClaim, failure: RecordedExchangeFailure) -> Result<(), Self::Error> {
        self.settle(claim, move |record| match record {
            ExchangeRecord::Pending { claim } | ExchangeRecord::OutcomeUnknown { claim } => ExchangeRecord::Failed {
                claim,
                failure: failure.clone(),
            },
            other => other,
        })
        .await
    }

    async fn load(&self, attempt_ref: &AuthorizationAttemptRef) -> Result<Option<ExchangeRecord>, Self::Error> {
        Ok(self.load_entry(attempt_ref).await?.map(|(record, _)| record))
    }
}

fn encode(record: &StoredExchangeRecord) -> Result<Vec<u8>, JournalStoreError> {
    serde_json::to_vec(record).map_err(|_| JournalStoreError::Invalid)
}

fn decode(bytes: &[u8]) -> Result<ExchangeRecord, JournalStoreError> {
    let stored: StoredExchangeRecord = serde_json::from_slice(bytes).map_err(|_| JournalStoreError::Invalid)?;
    stored.into_record()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredClaim {
    attempt_id: String,
    project_id: String,
    operation_id: String,
}

impl StoredClaim {
    fn from_claim(claim: &ExchangeClaim) -> Result<Self, JournalStoreError> {
        let attempt_id = claim
            .attempt_ref
            .attempt_id
            .as_option()
            .map(|attempt_id| attempt_id.value.clone())
            .ok_or(JournalStoreError::Invalid)?;
        let project_id = claim
            .attempt_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .map(|project_id| project_id.value.clone())
            .ok_or(JournalStoreError::Invalid)?;
        Ok(Self {
            attempt_id,
            project_id,
            operation_id: claim.operation_id.as_str().to_owned(),
        })
    }

    fn into_claim(self) -> Result<ExchangeClaim, JournalStoreError> {
        Ok(ExchangeClaim {
            attempt_ref: AuthorizationAttemptRef {
                attempt_id: AuthorizationAttemptId { value: self.attempt_id }.into(),
                resource_parent: ProjectResourceParent {
                    project_id: ProjectId { value: self.project_id }.into(),
                }
                .into(),
            },
            operation_id: ExchangeOperationId::new(self.operation_id).map_err(|_| JournalStoreError::Invalid)?,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredStaged {
    staged_secret_ref: String,
    bundle: TokenBundle,
}

impl StoredStaged {
    fn from_staged(staged: &StagedAuthorizationCode) -> Self {
        Self {
            staged_secret_ref: staged.staged_secret_ref.id.clone(),
            bundle: staged.bundle.clone(),
        }
    }

    fn into_staged(self) -> Result<StagedAuthorizationCode, JournalStoreError> {
        let staged = StagedAuthorizationCode {
            staged_secret_ref: SecretRef {
                id: self.staged_secret_ref,
            },
            bundle: self.bundle,
        };
        if staged.is_consistent() {
            Ok(staged)
        } else {
            Err(JournalStoreError::Invalid)
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct StoredFailure {
    reason: i32,
    provider_error: Option<i32>,
    retry_after_ms: Option<u64>,
}

impl StoredFailure {
    fn from_failure(failure: &RecordedExchangeFailure) -> Self {
        Self {
            reason: failure.reason.to_i32(),
            provider_error: failure.provider_error.map(|error| error.to_i32()),
            retry_after_ms: failure
                .retry_after
                .map(|retry_after| u64::try_from(retry_after.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    fn into_failure(self) -> Result<RecordedExchangeFailure, JournalStoreError> {
        Ok(RecordedExchangeFailure {
            reason: ExchangeFailureReason::from_i32(self.reason).ok_or(JournalStoreError::Invalid)?,
            provider_error: self
                .provider_error
                .map(|error| TokenEndpointError::from_i32(error).ok_or(JournalStoreError::Invalid))
                .transpose()?,
            retry_after: self.retry_after_ms.map(Duration::from_millis),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum StoredExchangeRecord {
    Pending { claim: StoredClaim },
    OutcomeUnknown { claim: StoredClaim },
    Staged { claim: StoredClaim, staged: StoredStaged },
    Failed { claim: StoredClaim, failure: StoredFailure },
}

impl StoredExchangeRecord {
    fn from_record(record: &ExchangeRecord) -> Result<Self, JournalStoreError> {
        Ok(match record {
            ExchangeRecord::Pending { claim } => Self::Pending {
                claim: StoredClaim::from_claim(claim)?,
            },
            ExchangeRecord::OutcomeUnknown { claim } => Self::OutcomeUnknown {
                claim: StoredClaim::from_claim(claim)?,
            },
            ExchangeRecord::Staged { claim, staged } => Self::Staged {
                claim: StoredClaim::from_claim(claim)?,
                staged: StoredStaged::from_staged(staged),
            },
            ExchangeRecord::Failed { claim, failure } => Self::Failed {
                claim: StoredClaim::from_claim(claim)?,
                failure: StoredFailure::from_failure(failure),
            },
        })
    }

    fn into_record(self) -> Result<ExchangeRecord, JournalStoreError> {
        Ok(match self {
            Self::Pending { claim } => ExchangeRecord::Pending {
                claim: claim.into_claim()?,
            },
            Self::OutcomeUnknown { claim } => ExchangeRecord::OutcomeUnknown {
                claim: claim.into_claim()?,
            },
            Self::Staged { claim, staged } => ExchangeRecord::Staged {
                claim: claim.into_claim()?,
                staged: staged.into_staged()?,
            },
            Self::Failed { claim, failure } => ExchangeRecord::Failed {
                claim: claim.into_claim()?,
                failure: failure.into_failure()?,
            },
        })
    }
}

/// A JetStream KV [`ExchangeJournalStore`] that only accepts operator-managed
/// buckets with durable, single-value-per-key semantics.
#[derive(Clone)]
pub struct JetStreamExchangeJournalStore {
    bucket: kv::Store,
}

impl JetStreamExchangeJournalStore {
    pub async fn open(context: &jetstream::Context) -> Result<Self, JetStreamExchangeJournalStoreError> {
        let bucket = context
            .get_key_value(EXCHANGE_JOURNAL_BUCKET)
            .await
            .map_err(JetStreamExchangeJournalStoreError::Bucket)?;
        let config = &bucket.stream.cached_info().config;
        if config.storage != jetstream::stream::StorageType::File
            || config.max_messages_per_subject != 1
            || config.num_replicas == 0
            || !(config.max_age.is_zero() || config.max_age >= EXCHANGE_JOURNAL_MIN_MAX_AGE)
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.persist_mode == Some(jetstream::stream::PersistenceMode::Async)
        {
            return Err(JetStreamExchangeJournalStoreError::UnsafeBucket);
        }
        Ok(Self { bucket })
    }

    pub fn from_bucket(bucket: kv::Store) -> Self {
        Self { bucket }
    }
}

impl ExchangeJournalStore for JetStreamExchangeJournalStore {
    async fn create(&self, key: &str, value: Vec<u8>) -> Result<(), JournalStoreError> {
        self.bucket
            .create(key, value.into())
            .await
            .map(|_| ())
            .map_err(|error| match error.kind() {
                kv::CreateErrorKind::AlreadyExists => JournalStoreError::AlreadyExists,
                kv::CreateErrorKind::InvalidKey => JournalStoreError::Invalid,
                _ => JournalStoreError::Unavailable,
            })
    }

    async fn read(&self, key: &str) -> Result<Option<StoredExchangeJournalEntry>, JournalStoreError> {
        match self.bucket.entry(key).await {
            Ok(Some(entry)) if entry.operation == kv::Operation::Put => Ok(Some(StoredExchangeJournalEntry {
                revision: entry.revision,
                value: entry.value.to_vec(),
            })),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == kv::EntryErrorKind::InvalidKey => Err(JournalStoreError::Invalid),
            Err(_) => Err(JournalStoreError::Unavailable),
        }
    }

    async fn update(&self, key: &str, value: Vec<u8>, revision: u64) -> Result<bool, JournalStoreError> {
        match self.bucket.update(key, value.into(), revision).await {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(false),
            Err(error) if error.kind() == kv::UpdateErrorKind::InvalidKey => Err(JournalStoreError::Invalid),
            Err(_) => Err(JournalStoreError::Unavailable),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JetStreamExchangeJournalStoreError {
    #[error("could not open the exchange journal bucket: {0}")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the exchange journal bucket does not preserve claims safely")]
    UnsafeBucket,
}
