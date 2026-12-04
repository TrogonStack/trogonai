use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{CredentialId, CredentialProvider, TenantId};

use crate::envelope::Envelope;
use crate::record_binding::RecordBinding;
use crate::stored_credential::StoredCredential;
use crate::{CredentialMaterial, CredentialStoreError, KmsProvider};

/// Seals and opens records for every store implementation.
pub(crate) struct RecordCodec {
    kms: Arc<dyn KmsProvider>,
}

impl RecordCodec {
    pub(crate) fn new(kms: Arc<dyn KmsProvider>) -> Self {
        Self { kms }
    }

    pub(crate) async fn seal(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        credential_id: &CredentialId,
        material: &CredentialMaterial,
        version: u32,
    ) -> Result<StoredCredential, CredentialStoreError> {
        let plaintext = serde_json::to_vec(material)?;
        let binding = RecordBinding {
            provider,
            tenant,
            credential_id,
            version,
        };
        let (envelope, ciphertext, nonce) = Envelope::seal(self.kms.as_ref(), &binding, &plaintext).await?;
        Ok(StoredCredential {
            version,
            last_rotated: SystemTime::now(),
            nonce,
            ciphertext,
            envelope,
        })
    }

    pub(crate) async fn open(
        &self,
        provider: CredentialProvider,
        tenant: &TenantId,
        credential_id: &CredentialId,
        stored: &StoredCredential,
    ) -> Result<CredentialMaterial, CredentialStoreError> {
        let binding = RecordBinding {
            provider,
            tenant,
            credential_id,
            version: stored.version,
        };
        let plaintext = stored
            .envelope
            .open(self.kms.as_ref(), &binding, &stored.ciphertext, &stored.nonce)
            .await?;
        Ok(serde_json::from_slice(&plaintext)?)
    }

    /// Re-seals a record for its own recorded tenant with the next version.
    pub(crate) async fn reseal(
        &self,
        provider: CredentialProvider,
        credential_id: &CredentialId,
        stored: &StoredCredential,
    ) -> Result<StoredCredential, CredentialStoreError> {
        let owner = &stored.envelope.tenant;
        let material = self.open(provider, owner, credential_id, stored).await?;
        self.seal(
            provider,
            owner,
            credential_id,
            &material,
            stored.version.saturating_add(1),
        )
        .await
    }
}
