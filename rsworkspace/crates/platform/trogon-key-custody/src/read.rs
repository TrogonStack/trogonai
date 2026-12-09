//! Read-only startup over pre-provisioned key-custody storage.
//!
//! This module attaches to the authoritative registration and default-key
//! histories without creating or reconciling anything. It is intended for a
//! data-plane process whose storage has already been provisioned and checked
//! by its control plane.

use std::time::Duration;

use async_nats::jetstream::stream::{Config, RetentionPolicy, StorageType};
use async_nats::jetstream::{self, kv};
use trogon_decider_nats::{
    JetStreamStore, KvConfigMismatchError, StreamConfigMismatchError, require_protected_history,
};

use crate::assembly::{
    CustodyAdmission, CustodyDefaultKeyRouter, CustodyKeyManagement, DefaultKeyStore, KeyCustodyStoreConfig,
    KeyCustodyStoreError, KeyCustodyStores, RegistrationStore,
};
use crate::default_key::{
    DefaultKeyRepository, DefaultKeySubjectResolver, KEY_CUSTODY_DEFAULT_KEY_STREAM,
    KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX,
};
use crate::openbao_binding_validation::{KvProtectedBindingRecords, OpenBaoTokenSource};
use crate::projection::{AdmissionView, KvProjection};
use crate::repository::{KeyCustodyRepository, RepositoryRegistrationReader};
use crate::routing::{DefaultKeyRouter, OpenBaoKeyManagement};
use crate::subject::{KEY_CUSTODY_EVENT_SUBJECT_PREFIX, KEY_CUSTODY_STREAM, KeyCustodySubjectResolver};

/// The read-only custody state needed by the KMS data plane.
///
/// The admission view always joins the rebuildable projection to the live
/// registration owner history. The binding records stay in their
/// service-private KV bucket. Opening this value performs no provisioning,
/// observation reconciliation, or registration administration.
#[derive(Clone)]
pub struct KeyCustodyRead {
    pub admission: CustodyAdmission,
    pub default_keys: DefaultKeyRepository<DefaultKeyStore>,
    pub registration: KeyCustodyRepository<RegistrationStore>,
    pub binding_records: KvProtectedBindingRecords,
}

impl KeyCustodyRead {
    /// Attaches to pre-provisioned custody storage.
    ///
    /// Missing or incompatible resources are refused. No stream, bucket, or
    /// projection entry is created.
    pub async fn open(js: jetstream::Context, config: KeyCustodyStoreConfig) -> Result<Self, KeyCustodyStoreError> {
        if config.projection_bucket == config.key_state_observations_bucket {
            return Err(KeyCustodyStoreError::ObservationBucketAliasesIndex {
                bucket: config.projection_bucket,
            });
        }

        let registration_stream = open_existing_stream(&js, registration_stream_contract()).await?;
        let default_key_stream = open_existing_stream(&js, default_key_stream_contract()).await?;
        let registration_snapshots = open_existing_durable_bucket(&js, config.registration_snapshots_bucket).await?;
        let default_key_snapshots = open_existing_durable_bucket(&js, config.default_key_snapshots_bucket).await?;
        let projection_index = open_existing_durable_bucket(&js, config.projection_bucket).await?;
        let observations = open_existing_durable_bucket(&js, config.key_state_observations_bucket).await?;
        let binding_records =
            KvProtectedBindingRecords::new(open_existing_durable_bucket(&js, config.binding_records_bucket).await?);

        let registration_store = JetStreamStore::builder(js.clone(), registration_stream, registration_snapshots)
            .with_subject_resolver(KeyCustodySubjectResolver::new(KEY_CUSTODY_EVENT_SUBJECT_PREFIX)?);
        let default_key_store = JetStreamStore::builder(js, default_key_stream, default_key_snapshots)
            .with_subject_resolver(DefaultKeySubjectResolver::new(KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX)?);
        let registration = KeyCustodyRepository::new(registration_store);
        let default_keys = DefaultKeyRepository::new(default_key_store);
        let projection = KvProjection::with_observation_store(projection_index, observations);
        let admission = AdmissionView::new(projection, RepositoryRegistrationReader::new(registration.clone()));

        Ok(Self {
            admission,
            default_keys,
            registration,
            binding_records,
        })
    }

    pub fn admission(&self) -> &CustodyAdmission {
        &self.admission
    }

    pub fn default_keys(&self) -> &DefaultKeyRepository<DefaultKeyStore> {
        &self.default_keys
    }

    pub fn registration(&self) -> &KeyCustodyRepository<RegistrationStore> {
        &self.registration
    }

    pub fn binding_records(&self) -> &KvProtectedBindingRecords {
        &self.binding_records
    }

    pub fn projection(&self) -> &KvProjection {
        self.admission.projection()
    }

    /// Builds the existing default-key router over the same live admission.
    pub fn default_key_router(&self) -> CustodyDefaultKeyRouter {
        DefaultKeyRouter::new(self.default_keys.clone(), self.admission.clone())
    }

    /// Builds the existing KMS data-plane composition over the same stores.
    pub fn key_management<H, T>(&self, http: H, tokens: T, timeout: Duration) -> CustodyKeyManagement<H, T>
    where
        H: Clone,
        T: OpenBaoTokenSource + Clone,
    {
        OpenBaoKeyManagement::new(
            self.admission.clone(),
            self.registration.clone(),
            self.binding_records.clone(),
            http,
            tokens,
            timeout,
        )
    }
}

impl KeyCustodyStores {
    /// Attaches to pre-provisioned custody storage without creating resources.
    pub async fn open_read_only(
        js: jetstream::Context,
        config: KeyCustodyStoreConfig,
    ) -> Result<KeyCustodyRead, KeyCustodyStoreError> {
        KeyCustodyRead::open(js, config).await
    }
}

fn registration_stream_contract() -> Config {
    Config {
        name: KEY_CUSTODY_STREAM.to_string(),
        subjects: vec![format!("{KEY_CUSTODY_EVENT_SUBJECT_PREFIX}.>")],
        retention: RetentionPolicy::Limits,
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

fn default_key_stream_contract() -> Config {
    Config {
        name: KEY_CUSTODY_DEFAULT_KEY_STREAM.to_string(),
        subjects: vec![format!("{KEY_CUSTODY_DEFAULT_KEY_SUBJECT_PREFIX}.>")],
        retention: RetentionPolicy::Limits,
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

async fn open_existing_stream(
    js: &jetstream::Context,
    required: Config,
) -> Result<jetstream::stream::Stream, KeyCustodyStoreError> {
    let stream_name = required.name.clone();
    let stream =
        js.get_stream(stream_name.clone())
            .await
            .map_err(|source| KeyCustodyStoreError::ReadStreamUnavailable {
                stream: stream_name.clone(),
                source,
            })?;
    validate_stream_contract(&required, &stream.cached_info().config).map_err(|source| {
        KeyCustodyStoreError::ReadStreamContract {
            stream: stream_name.clone(),
            source,
        }
    })?;
    require_protected_history(&stream.cached_info().config).map_err(|source| {
        KeyCustodyStoreError::ReadStreamHistory {
            stream: stream_name,
            source,
        }
    })?;
    Ok(stream)
}

fn validate_stream_contract(required: &Config, actual: &Config) -> Result<(), StreamConfigMismatchError> {
    if actual.retention != required.retention {
        return Err(StreamConfigMismatchError::Retention {
            stream: required.name.clone(),
            expected: required.retention,
            actual: actual.retention,
        });
    }
    if actual.allow_atomic_publish != required.allow_atomic_publish {
        return Err(StreamConfigMismatchError::AllowAtomicPublish {
            stream: required.name.clone(),
            expected: required.allow_atomic_publish,
            actual: actual.allow_atomic_publish,
        });
    }
    for subject in &required.subjects {
        if !actual.subjects.contains(subject) {
            return Err(StreamConfigMismatchError::MissingSubject {
                stream: required.name.clone(),
                subject: subject.clone(),
            });
        }
    }
    Ok(())
}

async fn open_existing_durable_bucket(
    js: &jetstream::Context,
    bucket: String,
) -> Result<kv::Store, KeyCustodyStoreError> {
    let store =
        js.get_key_value(bucket.clone())
            .await
            .map_err(|source| KeyCustodyStoreError::ReadBucketUnavailable {
                bucket: bucket.clone(),
                source,
            })?;
    let stream = &store.stream.cached_info().config;
    if stream.max_messages_per_subject != 1 {
        return Err(KeyCustodyStoreError::ReadBucketContract {
            bucket: bucket.clone(),
            source: KvConfigMismatchError::History {
                bucket,
                expected: 1,
                actual: stream.max_messages_per_subject,
            },
        });
    }
    if stream.storage != StorageType::File || !stream.max_age.is_zero() {
        return Err(KeyCustodyStoreError::BucketNotDurable { bucket });
    }
    Ok(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn required() -> Config {
        Config {
            name: "contract".to_string(),
            subjects: vec!["contract.>".to_string()],
            retention: RetentionPolicy::Limits,
            allow_atomic_publish: true,
            ..Default::default()
        }
    }

    #[test]
    fn stream_contract_requires_limits_retention() {
        let mut actual = required();
        actual.retention = RetentionPolicy::WorkQueue;

        assert!(matches!(
            validate_stream_contract(&required(), &actual),
            Err(StreamConfigMismatchError::Retention { .. })
        ));
    }

    #[test]
    fn stream_contract_requires_atomic_publish() {
        let mut actual = required();
        actual.allow_atomic_publish = false;

        assert!(matches!(
            validate_stream_contract(&required(), &actual),
            Err(StreamConfigMismatchError::AllowAtomicPublish { .. })
        ));
    }

    #[test]
    fn stream_contract_requires_the_configured_subject() {
        let mut actual = required();
        actual.subjects = vec!["other.>".to_string()];

        assert!(matches!(
            validate_stream_contract(&required(), &actual),
            Err(StreamConfigMismatchError::MissingSubject { .. })
        ));
    }
}
