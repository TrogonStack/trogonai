use trogon_credential_domain::{
    AuditCorrelationId, CompleteReleaseRequest, CredentialKey, CredentialVersion, InjectionLocation, RuntimeServiceId,
};

use super::{ReleaseDestination, TenantAccount};

/// A runtime service asking for one credential, as its NATS caller parsed it.
///
/// The tenant and the runtime service come from the connection, never from a
/// field the requester wrote, so no part of the identity here is self-asserted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseRequest {
    tenant: TenantAccount,
    runtime_service: RuntimeServiceId,
    credential: CredentialKey,
    destination: ReleaseDestination,
    location: InjectionLocation,
    correlation_id: AuditCorrelationId,
    static_version: Option<StaticVersionRequirement>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StaticVersionRequirement {
    pub expected: Option<CredentialVersion>,
}

impl ReleaseRequest {
    pub fn new(
        tenant: TenantAccount,
        runtime_service: RuntimeServiceId,
        credential: CredentialKey,
        destination: ReleaseDestination,
        location: InjectionLocation,
        correlation_id: AuditCorrelationId,
    ) -> Self {
        Self {
            tenant,
            runtime_service,
            credential,
            destination,
            location,
            correlation_id,
            static_version: None,
        }
    }

    pub(crate) fn requiring_static_version(mut self, requirement: StaticVersionRequirement) -> Self {
        self.static_version = Some(requirement);
        self
    }

    pub(crate) fn static_version(&self) -> Option<StaticVersionRequirement> {
        self.static_version
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn runtime_service(&self) -> &RuntimeServiceId {
        &self.runtime_service
    }

    pub fn credential(&self) -> &CredentialKey {
        &self.credential
    }

    pub fn destination(&self) -> &ReleaseDestination {
        &self.destination
    }

    pub fn location(&self) -> &InjectionLocation {
        &self.location
    }

    pub fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }

    /// The part of the request a release policy judges.
    pub fn policy_request(&self) -> CompleteReleaseRequest {
        CompleteReleaseRequest::new(
            self.runtime_service.clone(),
            self.destination.host().clone(),
            self.location.clone(),
        )
    }
}

#[cfg(test)]
mod tests;
