use std::fmt;
use std::sync::Arc;

use trogon_credential_domain::{AuditCorrelationId, CredentialVersion};
use trogon_std::{SecretString, SystemClock};

use super::openbao_app_role_session::OpenBaoClock;
use super::{
    OpenBaoAppRole, OpenBaoCaller, OpenBaoChildTokens, OpenBaoLoginError, OpenBaoMount, OpenBaoSecretStore,
    OpenBaoTransport, SecretDestroyReason, SecretMaterial, SecretStoreCasError, SecretStoreCorrelatedStageDestroy,
    SecretStoreCreateTokenSet, SecretStoreTokenSetCompareAndSet, SecretStoreTokenSetGet, TokenSetCreateError,
    TokenSetCreatePolicy, TokenSetLocator, TokenSetRef, TokenSetStoreError,
};

mod constants;

use constants::{
    CAS_CHILD_TOKEN_DISPLAY_NAME, CAS_CHILD_TOKEN_USES, CREATE_CHILD_TOKEN_DISPLAY_NAME, CREATE_CHILD_TOKEN_USES,
    DESTROY_CHILD_TOKEN_DISPLAY_NAME, DESTROY_CHILD_TOKEN_USES, READ_CHILD_TOKEN_DISPLAY_NAME, READ_CHILD_TOKEN_USES,
};

/// AppRole-backed token-set material for the native Broker.
///
/// Each operation mints a fresh child token through the caller-supplied token
/// role and policy. A read child is used for the metadata check and exact
/// version read; a compare-and-set child is used for the metadata check, the
/// conditional write, and the conflict reconciliation read. The adapter never
/// uses its AppRole login token as a KV credential, never falls back to a
/// static/admin token, and keeps neither child tokens nor returned plaintext
/// beyond the call that needs them.
///
/// `login` uses one child scope for both operations, matching the combined
/// `token-set-runtime` policy. `login_with_scopes` takes separate read and
/// write scopes when those permissions are split. If the two operations need
/// distinct AppRole identities, construct one adapter per identity and pass
/// each to the corresponding port.
///
/// The existing service configuration exposes only the legacy release-read
/// child scope. Startup must supply token-set scopes whose token roles allow
/// the corresponding policies, and the AppRole login policy must allow
/// `auth/token/create/<role>` for each selected token role, before it can use
/// this adapter.
#[derive(Clone)]
pub struct OpenBaoTokenSetMaterial {
    store: OpenBaoSecretStore,
    read_tokens: OpenBaoChildTokens,
    write_tokens: OpenBaoChildTokens,
}

/// Create-only token-set access through a dedicated AppRole child scope.
#[derive(Clone)]
pub struct OpenBaoTokenSetCreator {
    store: OpenBaoSecretStore,
    create_tokens: OpenBaoChildTokens,
}

/// Staged-envelope destruction through a dedicated AppRole child scope.
#[derive(Clone)]
pub struct OpenBaoStageDestroyer {
    store: OpenBaoSecretStore,
    destroy_tokens: OpenBaoChildTokens,
}

impl OpenBaoTokenSetMaterial {
    /// Reuses the authenticated AppRole session with an explicit creation role and policy.
    pub fn creator(&self, create_tokens: OpenBaoChildTokens) -> OpenBaoTokenSetCreator {
        OpenBaoTokenSetCreator {
            store: self.store.clone(),
            create_tokens,
        }
    }

    pub fn stage_destroyer(&self, destroy_tokens: OpenBaoChildTokens) -> OpenBaoStageDestroyer {
        OpenBaoStageDestroyer {
            store: self.store.clone(),
            destroy_tokens,
        }
    }

    pub async fn login(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        child_tokens: OpenBaoChildTokens,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_scopes_and_ca(
            address,
            transport,
            mount,
            approle,
            child_tokens.clone(),
            child_tokens,
            None,
        )
        .await
    }

    pub async fn login_with_scopes(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        read_tokens: OpenBaoChildTokens,
        write_tokens: OpenBaoChildTokens,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_scopes_and_ca(address, transport, mount, approle, read_tokens, write_tokens, None).await
    }

    pub async fn login_with_scopes_and_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        read_tokens: OpenBaoChildTokens,
        write_tokens: OpenBaoChildTokens,
        ca_pem: Option<&[u8]>,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_clock_and_ca(
            address,
            transport,
            mount,
            approle,
            read_tokens,
            write_tokens,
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
        read_tokens: OpenBaoChildTokens,
        write_tokens: OpenBaoChildTokens,
        clock: OpenBaoClock,
    ) -> Result<Self, OpenBaoLoginError> {
        Self::login_with_clock_and_ca(
            address,
            transport,
            mount,
            approle,
            read_tokens,
            write_tokens,
            None,
            clock,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn login_with_clock_and_ca(
        address: impl AsRef<str>,
        transport: OpenBaoTransport,
        mount: OpenBaoMount,
        approle: OpenBaoAppRole,
        read_tokens: OpenBaoChildTokens,
        write_tokens: OpenBaoChildTokens,
        ca_pem: Option<&[u8]>,
        clock: OpenBaoClock,
    ) -> Result<Self, OpenBaoLoginError> {
        let store =
            OpenBaoSecretStore::login_with_clock_and_ca(address, transport, mount, approle, ca_pem, clock).await?;
        Ok(Self {
            store,
            read_tokens,
            write_tokens,
        })
    }
}

impl SecretStoreCorrelatedStageDestroy for OpenBaoStageDestroyer {
    async fn destroy_staged_token_set(
        &self,
        token_set: &TokenSetRef,
        reason: &SecretDestroyReason,
        correlation_id: &AuditCorrelationId,
    ) -> Result<(), TokenSetStoreError> {
        if token_set.locator().create_policy() != TokenSetCreatePolicy::Staged
            || token_set.version() != CredentialVersion::initial()
        {
            return Err(TokenSetStoreError::BackendUnavailable {
                message: "stage destruction requires the initial staged token-set version".to_owned(),
            });
        }
        let child = self
            .store
            .mint_child_token(
                &self.destroy_tokens,
                correlation_id,
                DESTROY_CHILD_TOKEN_USES,
                DESTROY_CHILD_TOKEN_DISPLAY_NAME,
            )
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?;
        let caller = OpenBaoCaller::correlated(child, correlation_id.clone());
        self.store.destroy_token_set_as(token_set, reason, &caller).await
    }
}

impl SecretStoreCreateTokenSet for OpenBaoTokenSetCreator {
    async fn create_token_set(
        &self,
        locator: &TokenSetLocator,
        value: SecretString,
        policy: TokenSetCreatePolicy,
        correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetRef, TokenSetCreateError> {
        let required = locator.create_policy();
        if required != policy {
            return Err(TokenSetCreateError::StoragePolicy { policy: required });
        }
        let child = self
            .store
            .mint_child_token(
                &self.create_tokens,
                correlation_id,
                CREATE_CHILD_TOKEN_USES,
                CREATE_CHILD_TOKEN_DISPLAY_NAME,
            )
            .await
            .map_err(|_| TokenSetCreateError::Unavailable)?;
        self.store
            .for_child_token(child)
            .create_token_set(locator, value, policy, correlation_id)
            .await
    }
}

impl SecretStoreTokenSetGet for OpenBaoTokenSetMaterial {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        let child = self
            .store
            .mint_child_token(
                &self.read_tokens,
                correlation_id,
                READ_CHILD_TOKEN_USES,
                READ_CHILD_TOKEN_DISPLAY_NAME,
            )
            .await
            .map_err(|error| TokenSetStoreError::BackendUnavailable {
                message: error.to_string(),
            })?;
        self.store
            .for_child_token(child)
            .get_token_set(token_set, correlation_id)
            .await
    }
}

impl SecretStoreTokenSetCompareAndSet for OpenBaoTokenSetMaterial {
    async fn compare_and_set_token_set(
        &self,
        expected: &TokenSetRef,
        value: SecretString,
        correlation_id: &AuditCorrelationId,
    ) -> Result<TokenSetRef, SecretStoreCasError> {
        if expected.locator().create_policy() != TokenSetCreatePolicy::Live {
            return Err(SecretStoreCasError::StoragePolicy);
        }
        let child = self
            .store
            .mint_child_token(
                &self.write_tokens,
                correlation_id,
                CAS_CHILD_TOKEN_USES,
                CAS_CHILD_TOKEN_DISPLAY_NAME,
            )
            .await
            .map_err(|_| SecretStoreCasError::Unavailable)?;
        self.store
            .for_child_token(child)
            .compare_and_set_token_set(expected, value, correlation_id)
            .await
    }
}

impl fmt::Debug for OpenBaoTokenSetMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenBaoTokenSetMaterial")
            .field("store", &self.store)
            .field("read_tokens", &self.read_tokens)
            .field("write_tokens", &self.write_tokens)
            .finish()
    }
}

#[cfg(test)]
mod tests;
