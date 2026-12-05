use async_nats::jetstream::{self, kv, stream::RetentionPolicy};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};

use super::registry::{AccountIdentityStore, RegistryImage, RegistryStoreError, StoredRegistry};
use super::scope::RegistryScope;

/// Operator-managed, file-backed, non-expiring registry storage. The service
/// never creates it: an empty bucket is not evidence that no claims exist.
pub const ACCOUNT_IDENTITY_REGISTRY_BUCKET: &str = "SECRETS_ACCOUNT_IDENTITY_REGISTRY";

/// A JetStream KV implementation of the atomic registry image. One key holds
/// one parent's complete image, so every canonical/alias/receipt update is a
/// single revision-checked operation rather than a set of independent puts.
#[derive(Clone)]
pub struct JetStreamAccountIdentityStore {
    bucket: kv::Store,
}

impl JetStreamAccountIdentityStore {
    pub async fn open(context: &jetstream::Context) -> Result<Self, JetStreamAccountIdentityStoreError> {
        let bucket = context
            .get_key_value(ACCOUNT_IDENTITY_REGISTRY_BUCKET)
            .await
            .map_err(JetStreamAccountIdentityStoreError::Bucket)?;
        validate_bucket_config(&bucket.stream.cached_info().config)?;
        Ok(Self { bucket })
    }

    pub fn from_bucket(bucket: kv::Store) -> Self {
        Self { bucket }
    }
}

pub(super) fn validate_bucket_config(
    config: &jetstream::stream::Config,
) -> Result<(), JetStreamAccountIdentityStoreError> {
    let unsafe_config = config.storage != jetstream::stream::StorageType::File
        || config.persist_mode == Some(jetstream::stream::PersistenceMode::Async)
        || config.retention != RetentionPolicy::Limits
        || !config.deny_delete
        || config.no_ack
        || config.sealed
        || config.allow_message_ttl
        || config.allow_message_counter
        || !config.max_age.is_zero()
        || config.subject_transform.is_some()
        || config.max_messages_per_subject != 1
        || config.num_replicas == 0
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty());
    if unsafe_config {
        return Err(JetStreamAccountIdentityStoreError::UnsafeBucket);
    }
    Ok(())
}

impl AccountIdentityStore for JetStreamAccountIdentityStore {
    async fn read(&self, scope: &RegistryScope) -> Result<Option<StoredRegistry>, RegistryStoreError> {
        let key = registry_key(scope);
        match self.bucket.entry(key).await {
            Ok(Some(entry)) if entry.operation == kv::Operation::Put => {
                let image: RegistryImage =
                    serde_json::from_slice(&entry.value).map_err(|_| RegistryStoreError::Invalid)?;
                if &image.scope().map_err(|_| RegistryStoreError::Invalid)? != scope {
                    return Err(RegistryStoreError::Invalid);
                }
                image.validate().map_err(|_| RegistryStoreError::Invalid)?;
                Ok(Some(StoredRegistry::new(entry.revision, image)))
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == kv::EntryErrorKind::InvalidKey => Err(RegistryStoreError::Invalid),
            Err(_) => Err(RegistryStoreError::Unavailable),
        }
    }

    async fn create(&self, scope: &RegistryScope, image: RegistryImage) -> Result<StoredRegistry, RegistryStoreError> {
        let expected_scope = image.scope().map_err(|_| RegistryStoreError::Invalid)?;
        if &expected_scope != scope {
            return Err(RegistryStoreError::Invalid);
        }
        image.validate().map_err(|_| RegistryStoreError::Invalid)?;
        let value = serde_json::to_vec(&image).map_err(|_| RegistryStoreError::Invalid)?;
        let revision = self
            .bucket
            .create(registry_key(scope), value.into())
            .await
            .map_err(|error| match error.kind() {
                kv::CreateErrorKind::AlreadyExists => RegistryStoreError::Conflict,
                kv::CreateErrorKind::InvalidKey => RegistryStoreError::Invalid,
                _ => RegistryStoreError::Unavailable,
            })?;
        Ok(StoredRegistry::new(revision, image))
    }

    async fn compare_and_swap(
        &self,
        scope: &RegistryScope,
        expected_store_revision: u64,
        image: RegistryImage,
    ) -> Result<StoredRegistry, RegistryStoreError> {
        if expected_store_revision == 0 || image.scope().map_err(|_| RegistryStoreError::Invalid)? != *scope {
            return Err(RegistryStoreError::Invalid);
        }
        image.validate().map_err(|_| RegistryStoreError::Invalid)?;
        let value = serde_json::to_vec(&image).map_err(|_| RegistryStoreError::Invalid)?;
        let revision = self
            .bucket
            .update(registry_key(scope), value.into(), expected_store_revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => RegistryStoreError::Conflict,
                kv::UpdateErrorKind::InvalidKey => RegistryStoreError::Invalid,
                _ => RegistryStoreError::Unavailable,
            })?;
        Ok(StoredRegistry::new(revision, image))
    }
}

fn registry_key(scope: &RegistryScope) -> String {
    let mut hash = Sha256::new();
    for part in [scope.tenant().as_str().as_bytes(), scope.project().as_bytes()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    format!("registry-{}", URL_SAFE_NO_PAD.encode(hash.finalize()))
}

#[derive(Debug, thiserror::Error)]
pub enum JetStreamAccountIdentityStoreError {
    #[error("could not open the account-identity registry bucket: {0}")]
    Bucket(#[source] jetstream::context::KeyValueError),
    #[error("the account-identity registry bucket does not preserve durable custody state")]
    UnsafeBucket,
}
