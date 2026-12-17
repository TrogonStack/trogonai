use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::sync::Mutex;
use trogon_credential_domain::{
    AuditCorrelationId, CredentialIdentity, CredentialKey, CredentialMetadata, CredentialRef, CredentialStatus,
    CredentialVersion,
};
use trogon_std::SecretString;

use super::{
    SecretDestroyReason, SecretMaterial, SecretStoreCorrelatedGet, SecretStoreCreateError, SecretStoreDestroy,
    SecretStoreError, SecretStoreGet, SecretStoreMetadata, SecretStorePut, SecretStoreRevoke, SecretStoreRotate,
    StaticSecretRead, StaticSecretStore, fingerprint,
};

#[derive(Clone, Default)]
pub struct InMemorySecretStore {
    state: Arc<Mutex<InMemorySecretStoreState>>,
}

#[derive(Default)]
struct InMemorySecretStoreState {
    entries: BTreeMap<CredentialRef, StoredCredential>,
    static_secrets: BTreeMap<CredentialKey, (CredentialVersion, SecretString)>,
    correlation_ids: Vec<AuditCorrelationId>,
}

impl InMemorySecretStore {
    /// Simulate an out-of-band change in the backing store during a release test.
    pub async fn replace_static_for_test(&self, key: &CredentialKey, value: SecretString) -> CredentialVersion {
        let mut state = self.state.lock().await;
        let version = state
            .static_secrets
            .get(key)
            .map_or_else(CredentialVersion::initial, |(current, _)| current.next());
        state.static_secrets.insert(key.clone(), (version, value));
        version
    }

    /// Every correlation id a correlated operation was handed, oldest first.
    pub async fn correlation_ids(&self) -> Vec<AuditCorrelationId> {
        self.state.lock().await.correlation_ids.clone()
    }
}

#[derive(Clone)]
struct StoredCredential {
    material: Option<SecretMaterial>,
    metadata: CredentialMetadata,
    destroy_reason: Option<SecretDestroyReason>,
}

impl InMemorySecretStoreState {
    fn next_credential_ref(&self, identity: CredentialIdentity) -> CredentialRef {
        let key = identity.key();
        let version = self
            .entries
            .keys()
            .filter(|credential| credential.key() == key)
            .map(CredentialRef::version)
            .max()
            .map_or_else(CredentialVersion::initial, CredentialVersion::next);

        CredentialRef::new(identity, version)
    }

    fn put(&mut self, identity: CredentialIdentity, value: SecretString) -> Result<CredentialRef, SecretStoreError> {
        let credential = self.next_credential_ref(identity);
        let active_metadata = metadata(&credential, CredentialStatus::Active)?;
        for (stored_ref, stored) in &mut self.entries {
            if stored_ref.key() == credential.key() && stored.metadata.status() == CredentialStatus::Active {
                stored.metadata = metadata(stored_ref, CredentialStatus::Previous)?;
            }
        }
        self.entries.insert(
            credential.clone(),
            StoredCredential {
                material: Some(SecretMaterial::plaintext(value)),
                metadata: active_metadata,
                destroy_reason: None,
            },
        );
        Ok(credential)
    }
}

impl StaticSecretStore for InMemorySecretStore {
    async fn create_static(
        &self,
        key: &CredentialKey,
        value: SecretString,
        correlation: &AuditCorrelationId,
    ) -> Result<CredentialVersion, SecretStoreCreateError> {
        let mut state = self.state.lock().await;
        state.correlation_ids.push(correlation.clone());
        let std::collections::btree_map::Entry::Vacant(entry) = state.static_secrets.entry(key.clone()) else {
            return Err(SecretStoreCreateError::AlreadyExists);
        };
        entry.insert((CredentialVersion::initial(), value));
        Ok(CredentialVersion::initial())
    }

    async fn static_version(&self, key: &CredentialKey) -> Result<CredentialVersion, SecretStoreError> {
        self.state
            .lock()
            .await
            .static_secrets
            .get(key)
            .map(|(version, _)| *version)
            .ok_or_else(SecretStoreError::static_unavailable)
    }
}

impl StaticSecretRead for InMemorySecretStore {
    async fn get_static(
        &self,
        key: &CredentialKey,
        version: CredentialVersion,
        correlation: &AuditCorrelationId,
    ) -> Result<SecretString, SecretStoreError> {
        let mut state = self.state.lock().await;
        state.correlation_ids.push(correlation.clone());
        let (current, value) = state
            .static_secrets
            .get(key)
            .ok_or_else(SecretStoreError::static_unavailable)?;
        if *current != version {
            return Err(SecretStoreError::StaticVersionMismatch);
        }
        Ok(value.clone())
    }
}

impl SecretStorePut for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn put(&self, identity: CredentialIdentity, value: SecretString) -> Result<CredentialRef, Self::Error> {
        self.state.lock().await.put(identity, value)
    }
}

impl SecretStoreGet for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn get(&self, credential: &CredentialRef) -> Result<SecretMaterial, Self::Error> {
        let state = self.state.lock().await;
        let stored = state.entries.get(credential).ok_or_else(|| SecretStoreError::Missing {
            credential: credential.clone(),
        })?;
        let status = stored.metadata.status();
        match &stored.material {
            Some(material) if status.is_readable() => Ok(material.clone()),
            _ => Err(SecretStoreError::Unreadable {
                credential: credential.clone(),
                status,
            }),
        }
    }
}

impl SecretStoreCorrelatedGet for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn get_correlated(
        &self,
        credential: &CredentialRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, Self::Error> {
        self.state.lock().await.correlation_ids.push(correlation_id.clone());
        self.get(credential).await
    }
}

impl SecretStoreRotate for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn rotate(&self, credential: &CredentialRef, value: SecretString) -> Result<CredentialRef, Self::Error> {
        let mut state = self.state.lock().await;
        let stored = state
            .entries
            .get_mut(credential)
            .ok_or_else(|| SecretStoreError::Missing {
                credential: credential.clone(),
            })?;
        let status = stored.metadata.status();
        if !status.is_writable() {
            return Err(SecretStoreError::Unwritable {
                credential: credential.clone(),
                status,
            });
        }
        stored.metadata = metadata(credential, CredentialStatus::Previous)?;

        let new_credential = credential.next_version();
        let metadata = metadata(&new_credential, CredentialStatus::Active)?;
        state.entries.insert(
            new_credential.clone(),
            StoredCredential {
                material: Some(SecretMaterial::plaintext(value)),
                metadata,
                destroy_reason: None,
            },
        );

        Ok(new_credential)
    }
}

impl SecretStoreRevoke for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn revoke(&self, credential: &CredentialRef) -> Result<(), Self::Error> {
        let mut state = self.state.lock().await;
        let stored = state.entries.get(credential).ok_or_else(|| SecretStoreError::Missing {
            credential: credential.clone(),
        })?;
        let status = stored.metadata.status();
        if status == CredentialStatus::Destroyed {
            return Err(SecretStoreError::Unwritable {
                credential: credential.clone(),
                status,
            });
        }
        for (stored_ref, stored) in &mut state.entries {
            if stored_ref.key() == credential.key() && stored.metadata.status() != CredentialStatus::Destroyed {
                stored.metadata = metadata(stored_ref, CredentialStatus::Revoked)?;
            }
        }
        Ok(())
    }
}

impl SecretStoreDestroy for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn destroy(&self, credential: &CredentialRef, reason: &SecretDestroyReason) -> Result<(), Self::Error> {
        let mut state = self.state.lock().await;
        let stored = state
            .entries
            .get_mut(credential)
            .ok_or_else(|| SecretStoreError::Missing {
                credential: credential.clone(),
            })?;
        if stored.metadata.status() == CredentialStatus::Destroyed {
            return Ok(());
        }
        stored.material = None;
        stored.destroy_reason = Some(reason.clone());
        stored.metadata = metadata(credential, CredentialStatus::Destroyed)?;
        Ok(())
    }
}

impl SecretStoreMetadata for InMemorySecretStore {
    type Error = SecretStoreError;

    async fn metadata(&self, credential: &CredentialRef) -> Result<CredentialMetadata, Self::Error> {
        let state = self.state.lock().await;
        state
            .entries
            .get(credential)
            .map(|stored| stored.metadata.clone())
            .ok_or_else(|| SecretStoreError::Missing {
                credential: credential.clone(),
            })
    }
}

fn metadata(credential: &CredentialRef, status: CredentialStatus) -> Result<CredentialMetadata, SecretStoreError> {
    let fingerprint = fingerprint::digest("memory", credential).map_err(SecretStoreError::invalid_generated)?;
    Ok(CredentialMetadata::new(credential.clone(), status, fingerprint))
}

#[cfg(test)]
mod tests;
