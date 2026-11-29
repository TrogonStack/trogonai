use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse};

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
