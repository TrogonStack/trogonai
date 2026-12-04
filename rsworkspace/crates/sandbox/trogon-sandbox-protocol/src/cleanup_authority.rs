use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse, TenantId};

use crate::constants::INVALID_CLEANUP_SCOPE;
use crate::{VerbScope, VerifiedVerbScope};

/// The scope that authorizes the targeted cleanup `request`, when it arrived on `subject` carrying exactly `body` and
/// was signed for exactly the lease, worker, attempt and epoch it names.
///
/// A targeted cleanup destroys the backend resource its receipt names, even after a restart lost the worker's own
/// record of it, so a worker runs one only with this authority and answers any other with [`refused_cleanup`]. The
/// scope also carries the tenant the lease was signed for.
pub fn cleanup_authority(
    scope: Option<VerifiedVerbScope>,
    subject: &str,
    body: &[u8],
    request: &ProviderCleanupRequest,
) -> Option<VerbScope> {
    scope
        .filter(|scope| scope.matches(subject, body) && scope.scope().names_assignment(request))
        .map(|scope| scope.scope().clone())
}

/// The answer to a targeted cleanup that has no [`cleanup_authority`].
pub fn refused_cleanup(request: &ProviderCleanupRequest) -> ProviderCleanupResponse {
    ProviderCleanupResponse::Failed {
        identity: request.identity.clone(),
        message: INVALID_CLEANUP_SCOPE.to_owned(),
    }
}

/// Answers the targeted cleanup `request`, which arrived on `subject` carrying exactly `body` with the verified
/// `scope`: runs `cleanup` for the signed tenant when [`cleanup_authority`] grants it, and answers any other with
/// [`refused_cleanup`]. The tenant lets the ledger refuse a cleanup signed for a lease another tenant holds.
pub async fn answer_signed_cleanup<F, Fut>(
    scope: Option<VerifiedVerbScope>,
    subject: &str,
    body: &[u8],
    request: &ProviderCleanupRequest,
    cleanup: F,
) -> ProviderCleanupResponse
where
    F: FnOnce(TenantId) -> Fut,
    Fut: Future<Output = ProviderCleanupResponse>,
{
    match cleanup_authority(scope, subject, body, request) {
        Some(scope) => cleanup(scope.tenant).await,
        None => refused_cleanup(request),
    }
}
