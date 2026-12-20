//! The Secret Store port over the `trogon-secret-store` ports.
//!
//! # Identity and owner mapping
//!
//! A credential identity is derived from a scope and a kind. Every item
//! secret uses the dedicated `agent_vault` source kind:
//!
//! - owner: the fixed owner id `agent-vault`;
//! - source: `agent_vault`, an integration scope whose integration id is the
//!   item id (a UUID, which is a valid integration token);
//! - kind: `secret-token`.
//!
//! The derivation is deterministic, so the item id alone rebuilds the
//! identity. The domain [`SecretRef`] is `vault-item/<item id>` and carries no
//! version; the version travels separately as a [`SecretVersion`], mapped
//! one to one onto the credential version.

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{ItemId, SecretRef, SecretVersion};
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind, CredentialOwnerId, CredentialRef, CredentialScope, CredentialVersion,
    SourceIntegrationId, SourceKind,
};
use trogon_secret_store::{
    SecretDestroyReason, SecretStoreDestroy, SecretStoreError, SecretStorePut, SecretStoreRotate,
};
use trogon_std::SecretString;

use crate::plaintext::Plaintext;
use crate::ports::{PortError, VaultSecretStore};

const OWNER: &str = "agent-vault";
const REF_PREFIX: &str = "vault-item/";
const DESTROY_REASON: &str = "agent vault item destroyed";

/// Backs [`VaultSecretStore`] with any store that puts, rotates and destroys
/// credentials, such as `OpenBaoSecretStore`.
#[derive(Clone)]
pub struct CredentialSecretStore<S> {
    store: S,
}

impl<S> CredentialSecretStore<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

fn rejected(message: &str) -> PortError {
    PortError::Rejected(message.to_owned())
}

fn identity(item_id: &str) -> Result<CredentialIdentity, PortError> {
    let owner = CredentialOwnerId::new(OWNER).map_err(|_| rejected("invalid credential owner"))?;
    let integration =
        SourceIntegrationId::new(item_id).map_err(|_| rejected("item id is not a valid integration id"))?;
    Ok(CredentialIdentity::derive(
        CredentialScope::integration(owner, SourceKind::AgentVault, integration),
        CredentialKind::SecretToken,
    ))
}

fn item_of(secret_ref: &SecretRef) -> Result<&str, PortError> {
    secret_ref
        .as_str()
        .strip_prefix(REF_PREFIX)
        .ok_or_else(|| rejected("secret reference was not issued by this store"))
}

fn secret_version(version: CredentialVersion) -> Result<SecretVersion, PortError> {
    u32::try_from(version.get())
        .ok()
        .and_then(|number| SecretVersion::new(number).ok())
        .ok_or_else(|| rejected("secret version out of range"))
}

fn credential_version(version: SecretVersion) -> Result<CredentialVersion, PortError> {
    CredentialVersion::new(u64::from(version.get())).map_err(|_| rejected("invalid secret version"))
}

/// The credential an item's secret is stored under, at an exact version. A
/// reader of the Secret Store, such as the trusted-fill worker, rebuilds the
/// identity from the [`SecretRef`] with this, so it and the writer agree.
pub fn credential_ref(secret_ref: &SecretRef, version: SecretVersion) -> Result<CredentialRef, PortError> {
    Ok(CredentialRef::new(
        identity(item_of(secret_ref)?)?,
        credential_version(version)?,
    ))
}

fn secret(value: &Plaintext) -> Result<SecretString, PortError> {
    SecretString::new(value.expose()).map_err(|_| rejected("a secret value cannot be empty"))
}

fn port_error(error: SecretStoreError) -> PortError {
    match error {
        SecretStoreError::BackendUnavailable { .. } => {
            PortError::Unavailable("the secret store is unavailable".to_owned())
        }
        _ => PortError::Rejected("the secret store refused the request".to_owned()),
    }
}

impl<S> VaultSecretStore for CredentialSecretStore<S>
where
    S: SecretStorePut<Error = SecretStoreError>
        + SecretStoreRotate<Error = SecretStoreError>
        + SecretStoreDestroy<Error = SecretStoreError>,
{
    fn write_new<'a>(
        &'a self,
        item_id: &'a ItemId,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<(SecretRef, SecretVersion), PortError>> {
        async move {
            let item = item_id.to_string();
            let credential = self
                .store
                .put(identity(&item)?, secret(value)?)
                .await
                .map_err(port_error)?;
            let secret_ref =
                SecretRef::parse(format!("{REF_PREFIX}{item}")).map_err(|error| rejected(&error.to_string()))?;
            Ok((secret_ref, secret_version(credential.version())?))
        }
        .boxed()
    }

    fn write_version<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        current: SecretVersion,
        value: &'a Plaintext,
    ) -> BoxFuture<'a, Result<SecretVersion, PortError>> {
        async move {
            let current = CredentialRef::new(identity(item_of(secret_ref)?)?, credential_version(current)?);
            let next = self.store.rotate(&current, secret(value)?).await.map_err(port_error)?;
            secret_version(next.version())
        }
        .boxed()
    }

    fn destroy<'a>(&'a self, secret_ref: &'a SecretRef) -> BoxFuture<'a, Result<(), PortError>> {
        async move {
            let reason = SecretDestroyReason::new(DESTROY_REASON).map_err(|_| rejected("invalid destroy reason"))?;
            let credential = CredentialRef::new(identity(item_of(secret_ref)?)?, CredentialVersion::initial());
            match self.store.destroy(&credential, &reason).await {
                Ok(()) | Err(SecretStoreError::Missing { .. }) => Ok(()),
                Err(error) => Err(port_error(error)),
            }
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use trogon_secret_store::InMemorySecretStore;

    use super::*;

    fn item() -> ItemId {
        ItemId::parse("0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e").unwrap()
    }

    #[tokio::test]
    async fn writes_rotates_and_destroys_through_the_ports() {
        let store = CredentialSecretStore::new(InMemorySecretStore::default());
        let (secret_ref, first) = store
            .write_new(&item(), &Plaintext::new("one".to_owned()))
            .await
            .unwrap();
        assert_eq!(first.get(), 1);
        assert_eq!(secret_ref.as_str(), format!("vault-item/{}", item()));
        let second = store
            .write_version(&secret_ref, first, &Plaintext::new("two".to_owned()))
            .await
            .unwrap();
        assert_eq!(second.get(), 2);
        store.destroy(&secret_ref).await.unwrap();
        store.destroy(&secret_ref).await.unwrap();
    }

    #[tokio::test]
    async fn rotating_a_stale_version_is_refused() {
        let store = CredentialSecretStore::new(InMemorySecretStore::default());
        let (secret_ref, first) = store
            .write_new(&item(), &Plaintext::new("one".to_owned()))
            .await
            .unwrap();
        store
            .write_version(&secret_ref, first, &Plaintext::new("two".to_owned()))
            .await
            .unwrap();
        let stale = store
            .write_version(&secret_ref, first, &Plaintext::new("three".to_owned()))
            .await;
        assert!(matches!(stale, Err(PortError::Rejected(_))));
    }

    #[tokio::test]
    async fn a_reference_from_elsewhere_is_refused() {
        let store = CredentialSecretStore::new(InMemorySecretStore::default());
        let foreign = SecretRef::parse("secret:other").unwrap();
        let version = SecretVersion::new(1).unwrap();
        let result = store
            .write_version(&foreign, version, &Plaintext::new("x".to_owned()))
            .await;
        assert!(matches!(result, Err(PortError::Rejected(_))));
    }
}
