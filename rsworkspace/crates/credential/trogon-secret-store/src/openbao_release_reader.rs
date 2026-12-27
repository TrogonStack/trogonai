use std::fmt;
use std::sync::Arc;

use trogon_credential_domain::{AuditCorrelationId, CredentialKey, CredentialRef, CredentialVersion};
use trogon_std::{SecretString, SystemClock};

use super::constants::{CHILD_TOKEN_DISPLAY_NAME, CHILD_TOKEN_USES};
use super::openbao_app_role_session::OpenBaoClock;
use super::{
    OpenBaoAppRole, OpenBaoCaller, OpenBaoChildTokens, OpenBaoLoginError, OpenBaoMount, OpenBaoSecretStore,
    OpenBaoTransport, SecretMaterial, SecretStoreCorrelatedGet, SecretStoreError, StaticSecretRead,
};

/// Reads credential material for the secrets service's releases.
///
/// It logs in with an AppRole only, so the service never runs on a static
/// token. The login token can do nothing but mint children through one token
/// role and keep itself alive; each read mints its own child, good for that
/// read alone and carrying the release's correlation id in its metadata, so
/// OpenBao's audit log ties the read to the release, per ADR#0023 Decisions 3
/// and 6.
#[derive(Clone)]
pub struct OpenBaoReleaseReader {
    store: OpenBaoSecretStore,
    child_tokens: OpenBaoChildTokens,
}

impl OpenBaoReleaseReader {
    pub async fn login(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        child_tokens: OpenBaoChildTokens,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_ca(address, transport, mount, approle, child_tokens, None).await
    }

    pub async fn login_with_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        child_tokens: OpenBaoChildTokens,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_clock_and_ca(
            address,
            transport,
            mount,
            approle,
            child_tokens,
            ca_pem,
            Arc::new(SystemClock),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn login_with_clock(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        child_tokens: OpenBaoChildTokens,
        clock: OpenBaoClock,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_clock_and_ca(address, transport, mount, approle, child_tokens, None, clock).await
    }

    pub(crate) async fn login_with_clock_and_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        child_tokens: OpenBaoChildTokens,
        ca_pem: Option<&[u8]>,
        clock: OpenBaoClock,
    ) -> Result<Self, OpenBaoLoginError> {
        let store =
            OpenBaoSecretStore::login_with_clock_and_ca(address, transport, mount, approle, ca_pem, clock).await?;
        Ok(Self { store, child_tokens })
    }

    async fn mint_child(&self, correlation_id: &AuditCorrelationId) -> Result<SecretString, SecretStoreError> {
        self.store
            .mint_child_token(
                &self.child_tokens,
                correlation_id,
                CHILD_TOKEN_USES,
                CHILD_TOKEN_DISPLAY_NAME,
            )
            .await
    }
}

impl SecretStoreCorrelatedGet for OpenBaoReleaseReader {
    type Error = SecretStoreError;

    async fn get_correlated(
        &self,
        credential: &CredentialRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, Self::Error> {
        let child = self.mint_child(correlation_id).await?;
        self.store
            .read_material(credential, &OpenBaoCaller::correlated(child, correlation_id.clone()))
            .await
    }
}

impl StaticSecretRead for OpenBaoReleaseReader {
    async fn get_static(
        &self,
        key: &CredentialKey,
        version: CredentialVersion,
        correlation: &AuditCorrelationId,
    ) -> Result<SecretString, SecretStoreError> {
        let child = self.mint_child(correlation).await?;
        self.store
            .for_child_token(child)
            .get_static(key, version, correlation)
            .await
    }
}

impl fmt::Debug for OpenBaoReleaseReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBaoReleaseReader")
            .field("store", &self.store)
            .field("child_tokens", &self.child_tokens)
            .finish()
    }
}

#[cfg(test)]
mod tests;
