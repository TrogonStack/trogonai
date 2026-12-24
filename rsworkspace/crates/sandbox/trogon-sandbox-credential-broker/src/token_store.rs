use std::num::NonZeroU32;

use async_trait::async_trait;
use trogon_sandbox_contract::{CredentialError, CredentialId, CredentialScope, TokenId};

use crate::{IssuedToken, TokenRecord, TokenStoreError};

/// Where issued tokens live until they expire or are revoked.
#[async_trait]
pub trait TokenStore: Send + Sync {
    /// Records a token for `ttl_seconds` and returns its new identifier. The store is never given the token's
    /// value: that is the provider secret itself, and the store only needs to know whether a token is usable.
    async fn issue(
        &self,
        credential_id: &CredentialId,
        scope: &CredentialScope,
        ttl_seconds: NonZeroU32,
    ) -> Result<IssuedToken, TokenStoreError>;

    /// The record of a token that is still usable.
    async fn validate(&self, token_id: &TokenId) -> Result<TokenRecord, CredentialError>;

    /// Marks the token revoked. A token that is unknown, expired or already revoked is left alone.
    async fn revoke(&self, token_id: &TokenId) -> Result<(), TokenStoreError>;
}
