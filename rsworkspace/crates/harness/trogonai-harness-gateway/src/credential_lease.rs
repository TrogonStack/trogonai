//! Borrowing the credential one queued turn goes out with.

use trogonai_harness_types::{
    Credential, CredentialAccountId, CredentialLease, CredentialSource, DirectCredentialLease, TeamId,
};

/// The lease a turn hands to the gateway for one request.
///
/// Host-managed turns never borrow local authority, even when a secret is in
/// hand, because the host rather than the runtime authorizes those requests.
#[must_use]
pub fn active_credential_lease<'a>(
    secret: Option<&'a Credential>,
    source: Option<CredentialSource>,
    account_id: Option<&'a CredentialAccountId>,
    tenant: Option<&'a TeamId>,
) -> CredentialLease<'a> {
    if source == Some(CredentialSource::HostManaged) {
        return CredentialLease::HostManaged;
    }
    CredentialLease::Direct(DirectCredentialLease {
        secret,
        source,
        account_id,
        tenant_context: tenant,
    })
}

#[cfg(test)]
mod tests;
