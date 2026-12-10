use std::time::SystemTime;

use async_trait::async_trait;
use trogon_key_management::{ReadVerificationKeys, SignJws};
use trogon_sandbox_contract::CredentialError;
use trogon_wag_issuer::{Grant, GrantPolicy, GrantRequest, IssueError, WagIssuer};

/// Signs one tenant's grants. [`WagIssuer`] is the implementation; the trait only erases its custody and policy
/// types so the broker can hold one issuer per tenant.
#[async_trait]
pub trait TenantGrantIssuer: Send + Sync {
    async fn issue(&self, request: &GrantRequest<'_>, now: SystemTime) -> Result<Grant, CredentialError>;
}

#[async_trait]
impl<K, P> TenantGrantIssuer for WagIssuer<K, P>
where
    K: SignJws + ReadVerificationKeys<Error = <K as SignJws>::Error> + Send + Sync,
    P: GrantPolicy,
{
    async fn issue(&self, request: &GrantRequest<'_>, now: SystemTime) -> Result<Grant, CredentialError> {
        WagIssuer::issue(self, request, now).await.map_err(refusal)
    }
}

fn refusal<E: std::error::Error + 'static>(error: IssueError<E>) -> CredentialError {
    let message = error.to_string();
    match error {
        IssueError::NotPermitted => CredentialError::ScopeDenied { message },
        IssueError::AudienceMismatch => CredentialError::AudienceMismatch { message },
        _ => CredentialError::Backend { message },
    }
}
