use std::fmt;
use std::future::Future;
use std::time::SystemTime;

use trogon_credential_domain::RuntimeServiceId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptRef, Digest, ProviderSubjectKind,
};
use trogonai_secrets_exchange_proto::v1alpha1::AttemptRef;

use super::framing::{FingerprintBoundary, IdentityComponentRequirements};
use super::scope::RegistryScope;
use crate::{ReleaseCaller, RequesterXkey, TenantAccount};

/// The two protected account-identity methods.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountIdentityMethod {
    FingerprintAccountIdentity,
    GetAccountIdentityReceipt,
}

impl AccountIdentityMethod {
    pub const ALL: [Self; 2] = [Self::FingerprintAccountIdentity, Self::GetAccountIdentityReceipt];

    pub const fn name(self) -> &'static str {
        match self {
            Self::FingerprintAccountIdentity => "FingerprintAccountIdentity",
            Self::GetAccountIdentityReceipt => "GetAccountIdentityReceipt",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.name() == name)
    }
}

/// The service caller read from the protected subject. Nothing in the payload
/// participates in this identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountIdentityCaller {
    tenant: TenantAccount,
    service: RuntimeServiceId,
}

impl AccountIdentityCaller {
    pub fn from_subject(subject: &str, method: AccountIdentityMethod) -> Result<Self, AccountIdentityCallerError> {
        let tokens: Vec<&str> = subject.split('.').collect();
        let [tenant, "secrets", "v1", kind, id, "SecretExchangeService", actual] = tokens[..] else {
            return Err(AccountIdentityCallerError::OutsideEndpoint);
        };
        if actual != method.name() {
            return Err(AccountIdentityCallerError::OutsideEndpoint);
        }
        let caller = ReleaseCaller::from_route_tokens(tenant, kind, id).map_err(AccountIdentityCallerError::Caller)?;
        Ok(Self {
            tenant: caller.tenant().clone(),
            service: caller.runtime_service().clone(),
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn service(&self) -> &RuntimeServiceId {
        &self.service
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AccountIdentityCallerError {
    #[error("subject does not name an account-identity endpoint")]
    OutsideEndpoint,
    #[error("subject does not name a service caller")]
    Caller(#[from] crate::ReleaseCallerError),
}

/// The authoritative live attempt facts needed by both operations.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizedAttempt {
    pub tenant: TenantAccount,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef,
    pub correlation_id: AuditCorrelationId,
    pub attempt_expires_at: SystemTime,
    pub stage_written_at: SystemTime,
    pub connector_definition_digest: Digest,
    pub subject_kind: ProviderSubjectKind,
    pub identity_requirements: IdentityComponentRequirements,
    pub boundary: FingerprintBoundary,
    pub probe_supported: bool,
}

impl AuthorizedAttempt {
    pub fn registry_scope(&self) -> Result<RegistryScope, super::scope::RegistryScopeError> {
        let project = self
            .attempt_ref
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .map(|project| project.value.as_str())
            .unwrap_or_default();
        RegistryScope::new(self.tenant.clone(), project)
    }
}

/// A probe caller admitted as the registered probe-worker class, with the
/// xkey from its registration rather than from the request.
#[derive(Clone, Debug, PartialEq)]
pub struct AuthorizedProbeWorker {
    pub attempt: AuthorizedAttempt,
    pub worker_xkey: RequesterXkey,
}

/// The exact production authorities that must exist before this module can be
/// enabled. A missing authority is reported by owner rather than replaced by
/// a permissive default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountIdentityAuthorityOwner {
    ConnectionsServiceRegistry,
    ProbeWorkerRegistry,
    AuthorizationAttemptSource,
    ProviderAppAndReleaseSource,
    AccountIdentityKeyring,
    AccountIdentityRegistry,
    AccountIdentityRecoveryFence,
}

impl AccountIdentityAuthorityOwner {
    pub const fn description(self) -> &'static str {
        match self {
            Self::ConnectionsServiceRegistry => "Connector control registered connections-service authority",
            Self::ProbeWorkerRegistry => "Connector control registered identity-probe worker and xkey authority",
            Self::AuthorizationAttemptSource => "Connector authorization-attempt and staged-version authority",
            Self::ProviderAppAndReleaseSource => "Connector catalog ProviderApp and ConnectorRelease authority",
            Self::AccountIdentityKeyring => "secrets-service custody account-identity key authority",
            Self::AccountIdentityRegistry => "secrets-service durable account-identity registry",
            Self::AccountIdentityRecoveryFence => "secrets-service external monotonic registry recovery fence",
        }
    }
}

impl fmt::Display for AccountIdentityAuthorityOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AuthorityError {
    #[error("the caller or authorization scope is not admitted")]
    Denied,
    #[error("the release has no supported identity probe")]
    ProbeUnsupported,
    #[error("required authority is unavailable: {0:?}")]
    Unavailable(AccountIdentityAuthorityOwner),
}

/// Live authority for the registered connections service, probe worker and
/// exact attempt/stage/correlation binding.
pub trait AccountIdentityAuthority: Send + Sync + 'static {
    fn admit_connections(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<AuthorizedAttempt, AuthorityError>> + Send;

    fn admit_probe(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> impl Future<Output = Result<AuthorizedProbeWorker, AuthorityError>> + Send;
}

/// Fail-closed stand-in for a missing live authority.
#[derive(Clone, Copy, Debug)]
pub struct UnavailableAccountIdentityAuthority {
    owner: AccountIdentityAuthorityOwner,
}

impl UnavailableAccountIdentityAuthority {
    pub const fn new(owner: AccountIdentityAuthorityOwner) -> Self {
        Self { owner }
    }
}

impl AccountIdentityAuthority for UnavailableAccountIdentityAuthority {
    async fn admit_connections(
        &self,
        _caller: &AccountIdentityCaller,
        _attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        Err(AuthorityError::Unavailable(self.owner))
    }

    async fn admit_probe(
        &self,
        _caller: &AccountIdentityCaller,
        _attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        Err(AuthorityError::Unavailable(self.owner))
    }
}
