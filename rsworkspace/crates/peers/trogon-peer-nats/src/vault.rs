//! Durable encrypted JetStream content and presentation vault for peer ports.

mod codec;
mod constants;
mod crypto;
mod error;
mod profile;

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use trogon_nats::{
    NatsToken,
    jetstream::{NativeKvScope, StrictNativeKvStore},
};

use async_nats::jetstream::{self, kv, stream};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use trogon_decider_nats::ensure_bucket;
use trogon_peer::{SealedContentRef, TenantId};
use trogon_peer_service::{
    ContentBinding, ContentOpen, ContentSeal, MessageText, PeerAccess, PeerPortError, PreparedPresentation,
    PresentationInsert, PresentationKey, PresentationOrphan, PresentationRead,
};
use trogonai_proto::peers::v1alpha1 as proto;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::PeerTenant;
use crate::vault::codec::{decode_presentation, encode_presentation};
use crate::vault::crypto::VaultKeys;

pub use error::PeerVaultError;

use constants::{BUCKET_PREFIX, CONTENT_PREFIX, KEY_LEN, ORPHAN_PREFIX, PRESENTATION_PREFIX};
#[derive(Clone)]
pub struct PeerVault {
    inner: Arc<PeerVaultInner>,
}

struct PeerVaultInner {
    tenant: TenantId,
    keys: VaultKeys,
    bucket: StrictNativeKvStore,
    config: kv::Config,
}

impl PeerVault {
    pub async fn open(
        js: jetstream::Context,
        tenant: &str,
        master_key: [u8; KEY_LEN],
        max_bytes: NonZeroU32,
    ) -> Result<Self, PeerVaultError> {
        let peer_tenant = PeerTenant::new(tenant).map_err(|_| PeerVaultError::Tenant)?;
        let tenant = TenantId::new(peer_tenant.as_str()).map_err(|_| PeerVaultError::Tenant)?;
        let mut master = Zeroizing::new(master_key);
        let keys = VaultKeys::derive(&master, tenant.as_str())?;
        master.zeroize();

        let bucket_name = format!("{BUCKET_PREFIX}{}", tenant.as_str());
        let config = kv::Config {
            bucket: bucket_name.clone(),
            history: 1,
            max_bytes: i64::from(max_bytes.get()),
            max_value_size: i32::try_from(max_bytes.get()).unwrap_or(i32::MAX),
            max_age: std::time::Duration::ZERO,
            storage: stream::StorageType::File,
            ..Default::default()
        };
        let scope = NativeKvScope::new(NatsToken::new(&bucket_name).map_err(|_| PeerVaultError::Tenant)?)
            .map_err(|_| PeerVaultError::Tenant)?;
        ensure_bucket(&js, config.clone())
            .await
            .map_err(PeerVaultError::bucket)?;
        let bound = NonZeroUsize::new(65536).ok_or(PeerVaultError::Profile)?;
        let bucket = StrictNativeKvStore::new(js, scope, bound, std::time::Duration::from_secs(2))
            .await
            .map_err(PeerVaultError::bucket)?;
        profile::validate(&config, &bucket.bucket().stream.cached_info().config)?;
        Ok(Self {
            inner: Arc::new(PeerVaultInner {
                tenant,
                keys,
                bucket,
                config,
            }),
        })
    }

    fn require_vault_tenant(&self, other: &TenantId) -> Result<(), PeerPortError> {
        if self.inner.tenant.as_str() != other.as_str() {
            return Err(PeerPortError::Denied);
        }
        Ok(())
    }

    fn content_key(locator: &str) -> String {
        format!("{CONTENT_PREFIX}{locator}")
    }

    fn presentation_key(key: &PresentationKey) -> String {
        format!("{PRESENTATION_PREFIX}{}.{}", key.peer().as_str(), key.batch().as_str())
    }

    fn orphan_key(key: &PresentationKey) -> String {
        format!("{ORPHAN_PREFIX}{}.{}", key.peer().as_str(), key.batch().as_str())
    }

    async fn verify(&self) -> Result<(), PeerPortError> {
        let current = self
            .inner
            .bucket
            .bucket()
            .stream
            .get_info()
            .await
            .map_err(|source| PeerPortError::Backend(Box::new(source)))?;
        profile::validate(&self.inner.config, &current.config).map_err(PeerVaultError::into_port)
    }

    async fn put_create(&self, key: &str, value: Bytes) -> Result<Result<(), ExistingValue>, PeerPortError> {
        self.verify().await?;
        match self.inner.bucket.bucket().create(key, value).await {
            Ok(_) => Ok(Ok(())),
            Err(error) if error.kind() == kv::CreateErrorKind::AlreadyExists => {
                let entry = self
                    .inner
                    .bucket
                    .read_entry(key)
                    .await
                    .map_err(|source| PeerPortError::Backend(Box::new(source)))?
                    .ok_or(PeerPortError::Unavailable)?;
                if entry.operation != kv::Operation::Put {
                    return Err(PeerPortError::Unavailable);
                }
                Ok(Err(ExistingValue(entry.value)))
            }
            Err(source) => Err(PeerPortError::Backend(Box::new(source))),
        }
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, PeerPortError> {
        self.verify().await?;
        match self.inner.bucket.read_entry(key).await {
            Ok(Some(entry)) if entry.operation == kv::Operation::Put => Ok(Some(entry.value.to_vec())),
            Ok(_) => Ok(None),
            Err(source) => Err(PeerPortError::Backend(Box::new(source))),
        }
    }

    async fn seal_candidate(
        &self,
        locator: String,
        text: &MessageText,
        fingerprint: [u8; KEY_LEN],
        reuse_matching: bool,
    ) -> Result<ContentBinding, PeerPortError> {
        let envelope = self
            .inner
            .keys
            .seal_content(self.inner.tenant.as_str(), &locator, text.as_str().as_bytes())
            .map_err(PeerVaultError::into_port)?;
        let created_integrity = Sha256::digest(&envelope);
        let storage_key = Self::content_key(&locator);
        let integrity = match self.put_create(&storage_key, Bytes::from(envelope)).await? {
            Ok(()) => created_integrity,
            Err(ExistingValue(existing)) if reuse_matching => {
                let plaintext = self
                    .inner
                    .keys
                    .open_content(self.inner.tenant.as_str(), &locator, &existing)
                    .map_err(|_| PeerPortError::Integrity)?;
                if plaintext.as_slice() != text.as_str().as_bytes() {
                    return Err(PeerPortError::Conflict);
                }
                Sha256::digest(&existing)
            }
            Err(_) => return Err(PeerPortError::Unavailable),
        };
        ContentBinding::from_port(
            self.inner.tenant.clone(),
            SealedContentRef::new(proto::ClaimCheck {
                storage_ref: proto::StorageLocator { value: Some(locator) }.into(),
                digest: proto::Digest {
                    algorithm: Some("sha256".into()),
                    value: Some(integrity.to_vec()),
                }
                .into(),
            })
            .map_err(|_| PeerPortError::Integrity)?,
            u32::try_from(text.as_str().len()).map_err(|_| PeerPortError::Integrity)?,
            fingerprint.to_vec(),
        )
        .map_err(|_| PeerPortError::Integrity)
    }
}

struct ExistingValue(Bytes);

impl ContentSeal for PeerVault {
    fn retry_fingerprint(
        &self,
        scope: &PeerAccess,
        text: &MessageText,
    ) -> Result<Option<trogon_peer::ContentSemanticFingerprint>, PeerPortError> {
        self.require_vault_tenant(scope.owner().tenant())?;
        let fingerprint = self
            .inner
            .keys
            .semantic_fingerprint(self.inner.tenant.as_str(), text.as_str().as_bytes())
            .map_err(PeerVaultError::into_port)?;
        trogon_peer::ContentSemanticFingerprint::new(fingerprint.to_vec())
            .map(Some)
            .map_err(|_| PeerPortError::Integrity)
    }

    async fn seal_for_send(
        &self,
        scope: &PeerAccess,
        key: &trogon_peer::IdempotencyKey,
        text: &MessageText,
    ) -> Result<ContentBinding, PeerPortError> {
        self.require_vault_tenant(scope.owner().tenant())?;
        let fingerprint = self
            .inner
            .keys
            .semantic_fingerprint(self.inner.tenant.as_str(), text.as_str().as_bytes())
            .map_err(PeerVaultError::into_port)?;
        let digest = self
            .inner
            .keys
            .send_locator(
                self.inner.tenant.as_str(),
                scope.peer().as_str(),
                key.as_str(),
                &fingerprint,
            )
            .map_err(PeerVaultError::into_port)?;
        let locator = crypto::lowercase_hex(&digest);
        self.seal_candidate(locator, text, fingerprint, true).await
    }

    async fn seal(&self, scope: &PeerAccess, text: &MessageText) -> Result<ContentBinding, PeerPortError> {
        self.require_vault_tenant(scope.owner().tenant())?;
        let locator = Uuid::now_v7().to_string();
        let fingerprint = self
            .inner
            .keys
            .semantic_fingerprint(self.inner.tenant.as_str(), text.as_str().as_bytes())
            .map_err(PeerVaultError::into_port)?;
        self.seal_candidate(locator, text, fingerprint, false).await
    }
}

impl ContentOpen for PeerVault {
    async fn open(&self, scope: &PeerAccess, binding: &ContentBinding) -> Result<Option<MessageText>, PeerPortError> {
        self.require_vault_tenant(scope.owner().tenant())?;
        if binding.tenant().as_str() != self.inner.tenant.as_str() {
            return Err(PeerPortError::Denied);
        }
        let locator = binding.content().reference().as_str();
        let Some(envelope) = self.get_bytes(&Self::content_key(locator)).await? else {
            return Ok(None);
        };
        let integrity = Sha256::digest(&envelope);
        if integrity.as_slice() != binding.content().reference().integrity_digest() {
            return Err(PeerPortError::Integrity);
        }
        let plaintext = self
            .inner
            .keys
            .open_content(self.inner.tenant.as_str(), locator, &envelope)
            .map_err(|_| PeerPortError::Integrity)?;
        if plaintext.len() != binding.content().size() as usize {
            return Err(PeerPortError::Integrity);
        }
        let text = std::str::from_utf8(&plaintext).map_err(|_| PeerPortError::Integrity)?;
        let fingerprint = self
            .inner
            .keys
            .semantic_fingerprint(self.inner.tenant.as_str(), plaintext.as_slice())
            .map_err(|_| PeerPortError::Integrity)?;
        if fingerprint.as_slice() != binding.content().semantic_fingerprint() {
            return Err(PeerPortError::Integrity);
        }
        MessageText::new(text.to_owned())
            .map(Some)
            .map_err(|_| PeerPortError::Integrity)
    }
}

impl PresentationRead for PeerVault {
    async fn read(&self, key: &PresentationKey) -> Result<Option<PreparedPresentation>, PeerPortError> {
        self.require_vault_tenant(key.tenant())?;
        let Some(envelope) = self.get_bytes(&Self::presentation_key(key)).await? else {
            return Ok(None);
        };
        let plaintext = self
            .inner
            .keys
            .open_presentation(
                self.inner.tenant.as_str(),
                key.peer().as_str(),
                key.batch().as_str(),
                &envelope,
            )
            .map_err(|_| PeerPortError::Integrity)?;
        decode_presentation(&plaintext)
            .map(Some)
            .map_err(|_| PeerPortError::Integrity)
    }
}

impl PresentationInsert for PeerVault {
    async fn insert(&self, key: &PresentationKey, record: &PreparedPresentation) -> Result<(), PeerPortError> {
        self.require_vault_tenant(key.tenant())?;
        let plaintext = Zeroizing::new(encode_presentation(record).map_err(PeerVaultError::into_port)?);
        let envelope = self
            .inner
            .keys
            .seal_presentation(
                self.inner.tenant.as_str(),
                key.peer().as_str(),
                key.batch().as_str(),
                &plaintext,
            )
            .map_err(PeerVaultError::into_port)?;
        let storage_key = Self::presentation_key(key);
        match self.put_create(&storage_key, Bytes::from(envelope)).await? {
            Ok(()) => Ok(()),
            Err(ExistingValue(existing)) => {
                let existing_plain = self
                    .inner
                    .keys
                    .open_presentation(
                        self.inner.tenant.as_str(),
                        key.peer().as_str(),
                        key.batch().as_str(),
                        &existing,
                    )
                    .map_err(|_| PeerPortError::Integrity)?;
                let existing_record = decode_presentation(&existing_plain).map_err(|_| PeerPortError::Integrity)?;
                if &existing_record == record {
                    Ok(())
                } else {
                    Err(PeerPortError::Conflict)
                }
            }
        }
    }
}

impl PresentationOrphan for PeerVault {
    async fn orphan(&self, key: &PresentationKey) -> Result<(), PeerPortError> {
        self.require_vault_tenant(key.tenant())?;
        let marker = self
            .inner
            .keys
            .seal_presentation(
                self.inner.tenant.as_str(),
                key.peer().as_str(),
                key.batch().as_str(),
                b"orphan",
            )
            .map_err(PeerVaultError::into_port)?;
        match self.put_create(&Self::orphan_key(key), Bytes::from(marker)).await? {
            Ok(()) | Err(_) => Ok(()),
        }
    }
}
