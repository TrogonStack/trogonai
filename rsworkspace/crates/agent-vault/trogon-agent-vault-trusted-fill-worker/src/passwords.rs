//! Reads a login's password from the Secret Store.

use futures::FutureExt as _;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{SecretRef, SecretVersion};
use trogon_agent_vault_service::secret_store::credential_ref;
use trogon_secret_store::{SecretStoreError, SecretStoreGet};
use trogon_std::SecretString;

/// Why a password could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    /// No readable plaintext exists at that reference and version.
    #[error("no readable secret at that reference")]
    NotFound,
    /// The store could not be reached.
    #[error("the secret store is unavailable")]
    Unavailable,
}

/// Where the worker gets a password. The value is a `SecretString`, which
/// zeroizes its buffer when the last copy drops, and is never logged.
pub trait PasswordStore: Send + Sync {
    fn read<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        version: SecretVersion,
    ) -> BoxFuture<'a, Result<SecretString, PasswordError>>;
}

/// Reads through any `trogon-secret-store` store that can get a credential,
/// such as `OpenBaoSecretStore`, under the identity the service wrote it with.
#[derive(Clone)]
pub struct CredentialPasswords<S> {
    store: S,
}

impl<S> CredentialPasswords<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }
}

impl<S> PasswordStore for CredentialPasswords<S>
where
    S: SecretStoreGet<Error = SecretStoreError>,
{
    fn read<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        version: SecretVersion,
    ) -> BoxFuture<'a, Result<SecretString, PasswordError>> {
        async move {
            let credential = credential_ref(secret_ref, version).map_err(|_| PasswordError::NotFound)?;
            let material = self.store.get(&credential).await.map_err(|error| match error {
                SecretStoreError::BackendUnavailable { .. } => PasswordError::Unavailable,
                _ => PasswordError::NotFound,
            })?;
            let plaintext = material.as_plaintext().ok_or(PasswordError::NotFound)?;
            Ok(plaintext.clone())
        }
        .boxed()
    }
}
