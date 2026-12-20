//! The Agent Vault's secrets, read through the secret store ports.

use async_trait::async_trait;
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind, CredentialOwnerId, CredentialRef, CredentialScope, CredentialStatus,
    CredentialVersion, SourceIntegrationId, SourceKind,
};
use trogon_sandbox_protocol::RealValue;
use trogon_secret_store::{SecretStoreError, SecretStoreGet, SecretStoreMetadata};

use super::{SecretSourceError, SecretValueSource};

/// The owner the Agent Vault stores every item secret under.
const OWNER: &str = "agent-vault";
/// The reference the vault issues: `vault-item/<item id>`.
const REF_PREFIX: &str = "vault-item/";
/// Versions probed for the active one. A secret rotated more often than this
/// is read as missing rather than scanned without end.
const MAX_VERSION_SCAN: u32 = 1024;

/// Reads the active version of a vault item's secret.
///
/// The identity derivation repeats the vault service's `CredentialSecretStore`
/// (owner `agent-vault`, source `agent_vault` scoped to the item id, kind
/// `secret-token`), and the integration test writes through that type and reads
/// back through this one so the two cannot drift. A reference carries no
/// version, so the active one is found by asking the store for each version's
/// metadata in turn.
#[derive(Clone)]
pub struct CredentialStoreSource<S> {
    store: S,
}

impl<S> CredentialStoreSource<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

fn identity(secret_ref: &str) -> Result<CredentialIdentity, SecretSourceError> {
    let item = secret_ref.strip_prefix(REF_PREFIX).ok_or(SecretSourceError::NotFound)?;
    let owner = CredentialOwnerId::new(OWNER).map_err(|_| SecretSourceError::NotFound)?;
    let integration = SourceIntegrationId::new(item).map_err(|_| SecretSourceError::NotFound)?;
    Ok(CredentialIdentity::derive(
        CredentialScope::integration(owner, SourceKind::AgentVault, integration),
        CredentialKind::SecretToken,
    ))
}

fn unavailable(error: SecretStoreError) -> SecretSourceError {
    match error {
        SecretStoreError::Missing { .. } => SecretSourceError::NotFound,
        _ => SecretSourceError::Unavailable,
    }
}

#[async_trait]
impl<S> SecretValueSource for CredentialStoreSource<S>
where
    S: SecretStoreGet<Error = SecretStoreError> + SecretStoreMetadata<Error = SecretStoreError>,
{
    async fn resolve(&self, secret_ref: &str) -> Result<RealValue, SecretSourceError> {
        let identity = identity(secret_ref)?;
        let mut version = CredentialVersion::initial();
        let mut active = None;
        for _ in 0..MAX_VERSION_SCAN {
            let candidate = CredentialRef::new(identity.clone(), version);
            match self.store.metadata(&candidate).await {
                Ok(metadata) if metadata.status() == CredentialStatus::Active => {
                    active = Some(candidate);
                    break;
                }
                Ok(_) => version = version.next(),
                Err(SecretStoreError::Missing { .. }) => break,
                Err(error) => return Err(unavailable(error)),
            }
        }
        let credential = active.ok_or(SecretSourceError::NotFound)?;
        let material = self.store.get(&credential).await.map_err(unavailable)?;
        let plaintext = material.as_plaintext().ok_or(SecretSourceError::NotFound)?;
        Ok(RealValue::new(plaintext.as_str().to_owned()))
    }
}
