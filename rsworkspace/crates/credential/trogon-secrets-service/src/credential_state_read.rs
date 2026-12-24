use std::future::Future;

use trogon_credential_domain::{CredentialKey, CredentialVersion};
use trogonai_proto::gateway::credentials::state_v1::CredentialStateSnapshot;

use super::CredentialStateReadError;

/// The current state of one credential, folded from its stream.
pub trait CredentialStateRead: Send + Sync + 'static {
    /// Folds the credential's stream. `None` means the stream holds no events
    /// for it.
    fn read(
        &self,
        credential: &CredentialKey,
    ) -> impl Future<Output = Result<Option<CredentialStateSnapshot>, CredentialStateReadError>> + Send;
}

impl<T: CredentialStateRead> CredentialStateRead for Option<T> {
    async fn read(
        &self,
        credential: &CredentialKey,
    ) -> Result<Option<CredentialStateSnapshot>, CredentialStateReadError> {
        match self {
            Some(states) => states.read(credential).await,
            None => Ok(None),
        }
    }
}

/// Read a confirmed, tenant-scoped version without decoding a source event.
#[async_trait::async_trait]
pub trait StaticCredentialVersions: Send + Sync + 'static {
    async fn confirmed_version(
        &self,
        tenant: &crate::TenantAccount,
        key: &CredentialKey,
    ) -> Result<Option<CredentialVersion>, CredentialStateReadError>;
}
