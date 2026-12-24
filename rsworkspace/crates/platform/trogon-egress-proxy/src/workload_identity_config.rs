use std::num::NonZeroU64;

use trogon_nats::{DottedNatsToken, SubjectTokenViolationError};

use trogon_workload_identity::{
    IdentityConfig, RegistrationBinding, RegistrationError, UnixEndpoint, UnixEndpointError, WorkloadRole,
};
use trogon_workload_registration::LiveRegistration;

use crate::audit_config::AuditConfig;
use crate::trust_domain::TrustDomain;

#[derive(Debug, Clone)]
pub struct WorkloadIdentityConfig {
    pub(crate) identity: IdentityConfig,
    live: Box<LiveRegistration>,
    reply_inbox_prefix: DottedNatsToken,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkloadIdentityConfigError {
    #[error("workload identity endpoint is not an absolute Unix socket")]
    Endpoint(#[source] UnixEndpointError),
    #[error("workload registration is invalid")]
    Registration(#[source] RegistrationError),
    #[error("workload identity is outside the configured trust domain")]
    TrustDomain,
    #[error("registration scope does not name a live registration bucket")]
    Scope,
    #[error("workload reply inbox prefix is not a bounded NATS namespace")]
    ReplyPrefix(#[source] SubjectTokenViolationError),
}

impl WorkloadIdentityConfig {
    pub fn new(
        endpoint: &str,
        identity: &str,
        recovery_fence: NonZeroU64,
        trust_domain: &TrustDomain,
        audit: &AuditConfig,
    ) -> Result<Self, WorkloadIdentityConfigError> {
        let endpoint = UnixEndpoint::new(endpoint).map_err(WorkloadIdentityConfigError::Endpoint)?;
        let local = RegistrationBinding::new(
            identity,
            audit.identity.tenant().as_str(),
            audit.identity.project().as_str(),
            WorkloadRole::EgressProxy,
            None,
        )
        .map_err(WorkloadIdentityConfigError::Registration)?;
        if local.spiffe_id().trust_domain().to_string() != trust_domain.as_str() {
            return Err(WorkloadIdentityConfigError::TrustDomain);
        }
        let live = LiveRegistration::new(
            audit.identity.tenant().as_str(),
            audit.identity.project().as_str(),
            trust_domain.as_str(),
            recovery_fence,
        )
        .map_err(|_| WorkloadIdentityConfigError::Scope)?;
        let reply_inbox_prefix = DottedNatsToken::new(format!("_INBOX.egress.{}", live.bucket()))
            .map_err(WorkloadIdentityConfigError::ReplyPrefix)?;
        Ok(Self {
            identity: IdentityConfig::new(endpoint, local, recovery_fence),
            live: Box::new(live),
            reply_inbox_prefix,
        })
    }

    pub fn identity(&self) -> &IdentityConfig {
        &self.identity
    }

    /// The live registration the producer publishes for this proxy's scope and recovery fence.
    pub fn live(&self) -> &LiveRegistration {
        &self.live
    }

    /// The bucket the producer publishes this scope's live registration to, derived from the scope and recovery
    /// fence exactly as the producer derives it.
    pub fn registration_bucket(&self) -> &str {
        self.live.bucket()
    }

    pub fn registration_key(&self) -> String {
        self.live.key()
    }

    pub fn reply_inbox_prefix(&self) -> &DottedNatsToken {
        &self.reply_inbox_prefix
    }
}
