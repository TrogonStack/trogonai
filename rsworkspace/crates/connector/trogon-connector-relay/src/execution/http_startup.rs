//! Startup assembly for the native Connector HTTPS relay.
//!
//! The assembly keeps the three authority inputs distinct:
//!
//! - protected broker acquisition over the scoped Core NATS route;
//! - protected relay journal with its independently governed restore fence;
//! - live grant/audit authority and live generation revalidation.
//!
//! A runnable process must supply all three. Missing providers, missing
//! response-policy bytes, an unreviewed destination, or an origin/binding
//! mismatch fails startup instead of selecting a fallback.

use std::sync::Arc;

use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use trogon_aauth_verify::TimeSource;
use trogonai_proto::connections::catalog::v1alpha1::ProxyProfile;
use trogonai_proto::connections::types::v1alpha1::{Digest, HttpRequestRestrictions};

use super::completion_outbox::CompletionAuditOutbox;
use super::http_effect::{ConcurrencyBudget, HttpEffect, HttpEffectError};
use super::http_ingress::{
    HttpIngress, HttpIngressConfig, IngressAdmissionPort, IngressBudget, IngressLimits, IngressSetupError,
    TrustedHttpsEndpoint, TrustedHttpsOrigin,
};
use super::http_listener::{
    HttpsListenerConfig, IngressServiceFactory, RelayTlsConfig, RelayTlsFiles, SupervisedHttpsListener, TlsConfigError,
};
use super::http_transport::{EgressPolicy, TransportError};
use super::journaled_http::{
    AdmittedHttpBinding, HttpAdmissionError, HttpInvocationRevalidator, JournaledHttpExecutor,
};
use super::linear_response_policy::{LinearResponsePolicy, LinearResponsePolicyError, requires_linear_policy};
use super::{AcquisitionPort, AttestedConfirmationKey, AttestedKeyError, BrokerOnlyAcquisition};
use crate::journal::RelayJournal;

mod production;

pub use production::{
    ConnectionAuditConfig, ConnectorAuthorityConfig, ConnectorAuthorityConfigError, ConnectorHistoryConfig,
    ConnectorRuntimeConfig, ProductionConnectorAdmission, ProductionRelayRuntime, RelayJournalConfig,
    RelayJournalConfigError, RelayProductionInputs, RestoreFenceConfig, RestoreFenceConfigError,
};

/// Live grant, confirmation-key and revalidation state. This is deliberately
/// separate from the protected broker and journal inputs.
#[derive(Clone, Debug)]
pub struct LiveAuthorityInputs<A, R> {
    admission: A,
    revalidator: R,
    confirmation_key: AttestedConfirmationKey,
    grant_thumbprint: Digest,
    grant_expires_at: i64,
}

impl<A, R> LiveAuthorityInputs<A, R> {
    pub fn new(
        admission: A,
        revalidator: R,
        confirmation_key: AttestedConfirmationKey,
        grant_thumbprint: Digest,
        grant_expires_at: i64,
    ) -> Result<Self, LiveAuthorityError> {
        if grant_expires_at <= 0 {
            return Err(LiveAuthorityError::InvalidGrantExpiry);
        }
        confirmation_key.require_grant_thumbprint(&grant_thumbprint)?;
        Ok(Self {
            admission,
            revalidator,
            confirmation_key,
            grant_thumbprint,
            grant_expires_at,
        })
    }

    #[must_use]
    pub const fn admission(&self) -> &A {
        &self.admission
    }

    #[must_use]
    pub const fn revalidator(&self) -> &R {
        &self.revalidator
    }

    #[must_use]
    pub const fn confirmation_key(&self) -> &AttestedConfirmationKey {
        &self.confirmation_key
    }

    #[must_use]
    pub const fn grant_thumbprint(&self) -> &Digest {
        &self.grant_thumbprint
    }

    #[must_use]
    pub const fn grant_expires_at(&self) -> i64 {
        self.grant_expires_at
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum LiveAuthorityError {
    #[error("the live grant expiry is invalid")]
    InvalidGrantExpiry,
    #[error(transparent)]
    AttestedKey(#[from] AttestedKeyError),
}

/// The live authority provider. `Unwired` is the only value a deployment can
/// construct before a real provider exists, and it cannot start the relay.
#[derive(Clone, Debug)]
pub enum LiveAuthority<A, R> {
    Unwired,
    Connected(Box<LiveAuthorityInputs<A, R>>),
}

/// The protected broker acquisition input.
#[derive(Clone, Debug)]
pub enum ProtectedBroker<P> {
    Unwired,
    Connected(P),
}

/// The protected relay journal input.
#[derive(Clone, Debug)]
pub enum ProtectedJournal<J> {
    Unwired,
    Connected(J),
}

/// Deployment-registered response-policy bytes. The bytes are checked against
/// the profile's exact id and digest before they can be used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredResponsePolicy {
    bytes: Vec<u8>,
}

impl RegisteredResponsePolicy {
    #[must_use]
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self { bytes: bytes.into() }
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// All non-provider inputs needed to assemble the relay.
#[derive(Clone, Debug)]
pub struct RelayStartupConfig {
    listen: std::net::SocketAddr,
    tls: RelayTlsFiles,
    listener: HttpsListenerConfig,
    tenant: String,
    binding: AdmittedHttpBinding,
    profile: ProxyProfile,
    restrictions: Vec<HttpRequestRestrictions>,
    response_policy: Option<RegisteredResponsePolicy>,
    effect_concurrency: Arc<ConcurrencyBudget>,
    budget: Arc<IngressBudget>,
}

impl RelayStartupConfig {
    #[must_use]
    pub fn new(
        listen: std::net::SocketAddr,
        tls: RelayTlsFiles,
        listener: HttpsListenerConfig,
        tenant: impl Into<String>,
        binding: AdmittedHttpBinding,
        profile: ProxyProfile,
    ) -> Self {
        Self {
            listen,
            tls,
            listener,
            tenant: tenant.into(),
            binding,
            profile,
            restrictions: Vec::new(),
            response_policy: None,
            effect_concurrency: Arc::new(ConcurrencyBudget::default()),
            budget: Arc::new(IngressBudget::default()),
        }
    }

    #[must_use]
    pub fn with_restrictions(mut self, restrictions: Vec<HttpRequestRestrictions>) -> Self {
        self.restrictions = restrictions;
        self
    }

    #[must_use]
    pub fn with_registered_response_policy(mut self, policy: RegisteredResponsePolicy) -> Self {
        self.response_policy = Some(policy);
        self
    }

    #[must_use]
    pub fn with_effect_concurrency(mut self, concurrency: Arc<ConcurrencyBudget>) -> Self {
        self.effect_concurrency = concurrency;
        self
    }

    #[must_use]
    pub fn with_budget(mut self, budget: Arc<IngressBudget>) -> Self {
        self.budget = budget;
        self
    }

    /// Validates the origin, destination, restrictions, and response-policy
    /// registration. It does not require or contact any live provider.
    pub fn validate(self) -> Result<ValidatedRelayStartup, RelayStartupError> {
        if self.tenant.trim().is_empty() {
            return Err(RelayStartupError::MissingTenant);
        }
        let binding_origin = TrustedHttpsOrigin::parse(&self.binding.binding().relay_origin)?;
        if &binding_origin != self.listener.origin() {
            return Err(RelayStartupError::OriginMismatch);
        }
        super::http_transport::validate_destination(&self.profile, self.binding.binding())
            .map_err(RelayStartupError::Destination)?;
        if let Some(profile_restrictions) = self.profile.restrictions.as_option() {
            super::http_transport::validate_restrictions(std::slice::from_ref(profile_restrictions))
                .map_err(RelayStartupError::Restrictions)?;
        }
        super::http_transport::validate_restrictions(&self.restrictions).map_err(RelayStartupError::Restrictions)?;

        let response_policy = match self.profile.response_policy.as_option() {
            Some(reference) => {
                let registered = self
                    .response_policy
                    .as_ref()
                    .ok_or(RelayStartupError::ResponsePolicyRequired)?;
                Some(
                    LinearResponsePolicy::from_registration(reference, &registered.bytes)
                        .map_err(RelayStartupError::ResponsePolicy)?,
                )
            }
            None if requires_linear_policy(self.binding.binding()) => {
                return Err(RelayStartupError::ResponsePolicyRequired);
            }
            None => {
                if self.response_policy.is_some() {
                    return Err(RelayStartupError::UnexpectedResponsePolicy);
                }
                None
            }
        };

        Ok(ValidatedRelayStartup {
            config: self,
            response_policy,
        })
    }

    #[must_use]
    pub const fn listen(&self) -> std::net::SocketAddr {
        self.listen
    }

    #[must_use]
    pub const fn listener(&self) -> &HttpsListenerConfig {
        &self.listener
    }

    #[must_use]
    pub const fn binding(&self) -> &AdmittedHttpBinding {
        &self.binding
    }

    #[must_use]
    pub const fn profile(&self) -> &ProxyProfile {
        &self.profile
    }

    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.tenant
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayStartupError {
    #[error("tenant is required")]
    MissingTenant,
    #[error("the trusted relay origin is invalid")]
    Origin(#[from] super::http_ingress::IngressError),
    #[error("the listener origin does not match the admitted binding relay origin")]
    OriginMismatch,
    #[error("the provider destination is not admitted by the connector profile")]
    Destination(#[source] TransportError),
    #[error("the HTTP restriction configuration is invalid")]
    Restrictions(#[source] TransportError),
    #[error("the connector profile requires a registered response policy")]
    ResponsePolicyRequired,
    #[error("a response policy was supplied for a profile that does not use one")]
    UnexpectedResponsePolicy,
    #[error("the registered response policy is not usable")]
    ResponsePolicy(#[source] LinearResponsePolicyError),
    #[error("the live authority is not wired")]
    LiveAuthorityUnwired,
    #[error("the protected broker is not wired")]
    BrokerUnwired,
    #[error("the protected journal is not wired")]
    JournalUnwired,
    #[error("the protected relay journal could not be opened")]
    Journal(#[from] RelayJournalConfigError),
    #[error("the Connector authority could not be opened")]
    Authority(#[from] ConnectorAuthorityConfigError),
    #[error("the protected relay completion audit worker is unavailable")]
    CompletionAudit(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the provider effect is not usable")]
    Effect(#[from] HttpEffectError),
    #[error("the TLS configuration is not usable")]
    Tls(#[from] TlsConfigError),
    #[error("the listener configuration is not usable")]
    Listener(#[from] super::http_listener::HttpsListenerConfigError),
    #[error("cannot listen on {address}")]
    Bind {
        address: std::net::SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// A validated configuration that still needs the three provider inputs.
#[derive(Clone, Debug)]
pub struct ValidatedRelayStartup {
    config: RelayStartupConfig,
    response_policy: Option<LinearResponsePolicy>,
}

impl ValidatedRelayStartup {
    /// Builds the production assembly. Egress is the reviewed public-HTTPS
    /// policy, never a caller-selectable fallback.
    pub fn build<J, P, A, Q>(
        self,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A>,
    ) -> Result<RelayRuntime<J, P, A, Q>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
    {
        self.build_with_egress(EgressPolicy::reviewed(), journal, broker, authority)
    }

    #[cfg(test)]
    fn build_with_loopback_for_test<J, P, A, Q>(
        self,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A>,
    ) -> Result<RelayRuntime<J, P, A, Q>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
    {
        self.build_with_egress(EgressPolicy::loopback_fixture(), journal, broker, authority)
    }

    fn build_with_egress<J, P, A, Q>(
        self,
        egress: EgressPolicy,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A>,
    ) -> Result<RelayRuntime<J, P, A, Q>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
    {
        let journal = match journal {
            ProtectedJournal::Connected(journal) => journal,
            ProtectedJournal::Unwired => return Err(RelayStartupError::JournalUnwired),
        };
        let broker = match broker {
            ProtectedBroker::Connected(broker) => broker,
            ProtectedBroker::Unwired => return Err(RelayStartupError::BrokerUnwired),
        };
        let authority = match authority {
            LiveAuthority::Connected(authority) => *authority,
            LiveAuthority::Unwired => return Err(RelayStartupError::LiveAuthorityUnwired),
        };
        let LiveAuthorityInputs {
            admission,
            revalidator,
            confirmation_key,
            grant_thumbprint,
            grant_expires_at,
        } = authority;

        let effect = HttpEffect::with_validated_policy(
            self.config.binding.clone(),
            self.config.profile,
            self.config.restrictions.clone(),
            egress,
            self.config.listener.limits().transport(),
            Arc::clone(&self.config.effect_concurrency),
            self.response_policy,
        )?;
        let factory = RelayIngressFactory {
            journal,
            acquisition: Arc::new(broker),
            revalidator,
            authority: admission,
            binding: self.config.binding,
            tenant: self.config.tenant,
            confirmation_key,
            grant_thumbprint,
            grant_expires_at,
            budget: self.config.budget,
            limits: *self.config.listener.limits(),
            effect,
            clock: None,
        };
        let tls = RelayTlsConfig::from_pem_files(&self.config.tls)?;
        Ok(RelayRuntime {
            factory,
            tls,
            listener: self.config.listener,
            listen: self.config.listen,
            completion_audit: None,
        })
    }
}

/// The assembled relay. Bind it to start accepting, or inspect the factory and
/// TLS configuration before handing it to a process supervisor.
pub struct RelayRuntime<J, P, A, Q> {
    factory: RelayIngressFactory<J, P, A, Q>,
    tls: RelayTlsConfig,
    listener: HttpsListenerConfig,
    listen: std::net::SocketAddr,
    completion_audit: Option<CompletionAuditOutbox>,
}

impl<J, P, A, Q> RelayRuntime<J, P, A, Q>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
{
    #[must_use]
    pub const fn ingress_factory(&self) -> &RelayIngressFactory<J, P, A, Q> {
        &self.factory
    }

    #[must_use]
    pub const fn tls_config(&self) -> &RelayTlsConfig {
        &self.tls
    }

    #[must_use]
    pub const fn listener_config(&self) -> &HttpsListenerConfig {
        &self.listener
    }

    #[must_use]
    pub const fn listen_address(&self) -> std::net::SocketAddr {
        self.listen
    }

    #[cfg(test)]
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn TimeSource>) -> Self {
        self.factory.clock = Some(clock);
        self
    }

    pub async fn bind(self) -> Result<SupervisedHttpsListener<RelayIngressFactory<J, P, A, Q>>, RelayStartupError> {
        let listener = TcpListener::bind(self.listen)
            .await
            .map_err(|source| RelayStartupError::Bind {
                address: self.listen,
                source,
            })?;
        Ok(
            SupervisedHttpsListener::new(listener, self.tls, Arc::new(self.factory), self.listener)
                .with_completion_audit(self.completion_audit),
        )
    }

    pub async fn run(self, shutdown: CancellationToken) -> Result<(), RelayStartupError> {
        self.bind()
            .await?
            .run_checked(shutdown)
            .await
            .map_err(RelayStartupError::CompletionAudit)
    }
}

/// Per-connection ingress factory. It carries the protected journal and broker
/// and the live authority separately; `build` is called only with a
/// post-handshake [`TrustedHttpsEndpoint`].
pub struct RelayIngressFactory<J, P, A, Q> {
    journal: J,
    acquisition: Arc<P>,
    revalidator: A,
    authority: Q,
    binding: AdmittedHttpBinding,
    tenant: String,
    confirmation_key: AttestedConfirmationKey,
    grant_thumbprint: Digest,
    grant_expires_at: i64,
    budget: Arc<IngressBudget>,
    limits: IngressLimits,
    effect: HttpEffect,
    clock: Option<Arc<dyn TimeSource>>,
}

impl<J, P, A, Q> std::fmt::Debug for RelayIngressFactory<J, P, A, Q> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayIngressFactory")
            .field("tenant", &self.tenant)
            .field("grant_expires_at", &self.grant_expires_at)
            .field("has_test_clock", &self.clock.is_some())
            .finish_non_exhaustive()
    }
}

impl<J, P, A, Q> RelayIngressFactory<J, P, A, Q>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
{
    fn build_ingress(
        &self,
        endpoint: TrustedHttpsEndpoint,
    ) -> Result<HttpIngress<J, Arc<P>, A, HttpEffect, Q>, RelayIngressFactoryError> {
        let mut admission = super::http_admission::HttpAdmission::new(
            self.journal.clone(),
            self.tenant.clone(),
            self.binding.clone(),
            self.confirmation_key.clone(),
            &self.grant_thumbprint,
            self.grant_expires_at,
        )?;
        if let Some(clock) = &self.clock {
            admission = admission.with_clock(Arc::clone(clock));
        }
        let executor = JournaledHttpExecutor::new(
            self.journal.clone(),
            BrokerOnlyAcquisition::new(self.acquisition.clone()),
            self.revalidator.clone(),
            self.effect.clone(),
            self.binding.clone(),
            self.tenant.clone(),
        )?;
        let config = HttpIngressConfig::new(endpoint, Arc::clone(&self.budget), self.limits, self.grant_expires_at)?;
        Ok(HttpIngress::new(admission, executor, self.authority.clone(), config)?)
    }
}

impl<J, P, A, Q> IngressServiceFactory for RelayIngressFactory<J, P, A, Q>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
{
    type Service = HttpIngress<J, Arc<P>, A, HttpEffect, Q>;
    type Error = RelayIngressFactoryError;

    fn build(&self, endpoint: TrustedHttpsEndpoint) -> Result<Self::Service, Self::Error> {
        self.build_ingress(endpoint)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayIngressFactoryError {
    #[error(transparent)]
    Admission(#[from] super::HttpAdmissionSetupError),
    #[error(transparent)]
    Executor(#[from] HttpAdmissionError),
    #[error(transparent)]
    Ingress(#[from] IngressSetupError),
}

#[cfg(test)]
mod tests;
