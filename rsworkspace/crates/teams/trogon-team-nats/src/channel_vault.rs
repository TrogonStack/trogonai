//! Durable encrypted JetStream claim-check vault for channel message payloads.

mod constants;
mod crypto;
mod error;
mod profile;

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;

use async_nats::jetstream::{self, kv, stream};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use trogon_decider_nats::ensure_bucket;
use trogon_nats::{
    NatsToken,
    jetstream::{NativeKvScope, StrictNativeKvStore},
};
use trogon_team::{ChannelPrincipal, ChannelStreamId, MessageId, SealedPayloadRef};
use zeroize::{Zeroize, Zeroizing};

use crate::channel_vault::constants::{BUCKET_PREFIX, KEY_LEN, MAX_PLAINTEXT_BYTES, PAYLOAD_PREFIX};
use crate::channel_vault::crypto::VaultKeys;

pub use error::ChannelVaultError;

/// Tenant-scoped JetStream vault that seals channel message plaintext behind claim checks.
#[derive(Clone)]
pub struct ChannelVault {
    inner: Arc<ChannelVaultInner>,
}

struct ChannelVaultInner {
    tenant: String,
    keys: VaultKeys,
    bucket: StrictNativeKvStore,
    config: kv::Config,
}

impl ChannelVault {
    pub async fn open(
        js: jetstream::Context,
        tenant: &str,
        key: [u8; KEY_LEN],
        capacity: NonZeroU32,
    ) -> Result<Self, ChannelVaultError> {
        if tenant.is_empty() {
            return Err(ChannelVaultError::Tenant);
        }
        let bucket_name = format!("{BUCKET_PREFIX}{tenant}");
        let scope = NativeKvScope::new(NatsToken::new(&bucket_name).map_err(|_| ChannelVaultError::Tenant)?)
            .map_err(|_| ChannelVaultError::Tenant)?;

        let mut master = Zeroizing::new(key);
        let keys = VaultKeys::derive(&master, tenant)?;
        master.zeroize();

        let config = kv::Config {
            bucket: bucket_name,
            history: 1,
            max_bytes: i64::from(capacity.get()),
            max_value_size: i32::try_from(capacity.get()).unwrap_or(i32::MAX),
            max_age: std::time::Duration::ZERO,
            storage: stream::StorageType::File,
            ..Default::default()
        };
        ensure_bucket(&js, config.clone())
            .await
            .map_err(ChannelVaultError::bucket)?;
        let bound = NonZeroUsize::new(65536).ok_or(ChannelVaultError::Profile)?;
        let bucket = StrictNativeKvStore::new(js, scope, bound, std::time::Duration::from_secs(2))
            .await
            .map_err(ChannelVaultError::bucket)?;
        profile::validate(&config, &bucket.bucket().stream.cached_info().config)?;
        Ok(Self {
            inner: Arc::new(ChannelVaultInner {
                tenant: tenant.to_owned(),
                keys,
                bucket,
                config,
            }),
        })
    }

    pub async fn seal(
        &self,
        stream: &ChannelStreamId,
        sender: &ChannelPrincipal,
        message_id: &MessageId,
        text: &str,
    ) -> Result<SealedPayloadRef, ChannelVaultError> {
        self.require_scope(stream)?;
        if text.is_empty() || text.len() > MAX_PLAINTEXT_BYTES {
            return Err(ChannelVaultError::Bound);
        }

        let locator = self.payload_locator(stream, sender, message_id)?;
        let envelope = self.inner.keys.seal_content(
            self.inner.tenant.as_str(),
            stream.as_ref(),
            sender.as_str(),
            message_id.as_str(),
            text.as_bytes(),
        )?;
        let digest = Sha256::digest(&envelope);
        let key = Self::storage_key(&locator);

        match self.put_create(&key, Bytes::from(envelope)).await? {
            Ok(()) => SealedPayloadRef::new(locator, digest.into()).map_err(|_| ChannelVaultError::Integrity),
            Err(ExistingValue(existing)) => {
                let existing_plain = self
                    .inner
                    .keys
                    .open_content(
                        self.inner.tenant.as_str(),
                        stream.as_ref(),
                        sender.as_str(),
                        message_id.as_str(),
                        &existing,
                    )
                    .map_err(|_| ChannelVaultError::Integrity)?;
                if existing_plain.as_slice() != text.as_bytes() {
                    return Err(ChannelVaultError::Conflict);
                }
                let existing_digest = Sha256::digest(&existing);
                SealedPayloadRef::new(locator, existing_digest.into()).map_err(|_| ChannelVaultError::Integrity)
            }
        }
    }

    pub async fn read(
        &self,
        stream: &ChannelStreamId,
        sender: &ChannelPrincipal,
        message_id: &MessageId,
        payload: &SealedPayloadRef,
    ) -> Result<String, ChannelVaultError> {
        self.require_scope(stream)?;
        let locator = self.payload_locator(stream, sender, message_id)?;
        if payload.locator() != locator {
            return Err(ChannelVaultError::Integrity);
        }
        let Some(envelope) = self.get_bytes(&Self::storage_key(&locator)).await? else {
            return Err(ChannelVaultError::Missing);
        };
        let digest = Sha256::digest(&envelope);
        if digest.as_slice() != payload.sha256() {
            return Err(ChannelVaultError::Integrity);
        }
        let plaintext = self
            .inner
            .keys
            .open_content(
                self.inner.tenant.as_str(),
                stream.as_ref(),
                sender.as_str(),
                message_id.as_str(),
                &envelope,
            )
            .map_err(|_| ChannelVaultError::Integrity)?;
        if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(ChannelVaultError::Integrity);
        }
        String::from_utf8(plaintext.to_vec()).map_err(|_| ChannelVaultError::Integrity)
    }

    fn require_scope(&self, stream: &ChannelStreamId) -> Result<(), ChannelVaultError> {
        if stream.scope().tenant_id != self.inner.tenant {
            return Err(ChannelVaultError::Denied);
        }
        Ok(())
    }

    fn payload_locator(
        &self,
        stream: &ChannelStreamId,
        sender: &ChannelPrincipal,
        message_id: &MessageId,
    ) -> Result<String, ChannelVaultError> {
        let digest = self.inner.keys.locator(
            self.inner.tenant.as_str(),
            stream.as_ref(),
            sender.as_str(),
            message_id.as_str(),
        )?;
        Ok(hex::encode(digest))
    }

    fn storage_key(locator: &str) -> String {
        format!("{PAYLOAD_PREFIX}{locator}")
    }

    async fn verify(&self) -> Result<(), ChannelVaultError> {
        let current = self
            .inner
            .bucket
            .bucket()
            .stream
            .get_info()
            .await
            .map_err(ChannelVaultError::bucket)?;
        profile::validate(&self.inner.config, &current.config)
    }

    async fn put_create(&self, key: &str, value: Bytes) -> Result<Result<(), ExistingValue>, ChannelVaultError> {
        self.verify().await?;
        match self.inner.bucket.bucket().create(key, value).await {
            Ok(_) => Ok(Ok(())),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                let entry = self
                    .inner
                    .bucket
                    .read_entry(key)
                    .await
                    .map_err(ChannelVaultError::bucket)?
                    .ok_or(ChannelVaultError::Missing)?;
                Ok(Err(ExistingValue(entry.value.to_vec())))
            }
            Err(source) => Err(ChannelVaultError::bucket(source)),
        }
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, ChannelVaultError> {
        self.verify().await?;
        match self.inner.bucket.read_entry(key).await {
            Ok(Some(entry)) if entry.operation == kv::Operation::Put => Ok(Some(entry.value.to_vec())),
            Ok(_) => Ok(None),
            Err(source) => Err(ChannelVaultError::bucket(source)),
        }
    }
}

struct ExistingValue(Vec<u8>);
