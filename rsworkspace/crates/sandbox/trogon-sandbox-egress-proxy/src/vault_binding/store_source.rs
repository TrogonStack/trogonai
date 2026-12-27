//! The Agent Vault's secrets, read through the secret store ports.

use async_trait::async_trait;
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind, CredentialOwnerId, CredentialRef, CredentialScope, CredentialVersion,
    SourceIntegrationId, SourceKind,
};
use trogon_sandbox_protocol::RealValue;
use trogon_secret_store::{SecretStoreError, SecretStoreGet};

use super::{SecretSourceError, SecretValueSource};

/// The owner the Agent Vault stores every item secret under.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "credential identity labels are private to this adapter"
    )
)]
const OWNER: &str = "agent-vault";
/// The reference the vault issues: `vault-item/<item id>`.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        constant_outside_constants_module,
        reason = "credential identity labels are private to this adapter"
    )
)]
const REF_PREFIX: &str = "vault-item/";
/// Reads one version of a vault item's secret.
///
/// The identity derivation repeats the vault service's `CredentialSecretStore`
/// (owner `agent-vault`, source `agent_vault` scoped to the item id, kind
/// `secret-token`), and the integration test writes through that type and reads
/// back through this one so the two cannot drift. A reference carries no
/// version, so the bind request names the exact version to read.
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
    S: SecretStoreGet<Error = SecretStoreError>,
{
    async fn resolve(&self, secret_ref: &str, secret_version: u32) -> Result<RealValue, SecretSourceError> {
        let version = CredentialVersion::new(u64::from(secret_version)).map_err(|_| SecretSourceError::NotFound)?;
        let credential = CredentialRef::new(identity(secret_ref)?, version);
        let material = self.store.get(&credential).await.map_err(unavailable)?;
        let plaintext = material.as_plaintext().ok_or(SecretSourceError::NotFound)?;
        Ok(RealValue::new(plaintext.as_str().to_owned()))
    }
}
