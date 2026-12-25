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
use trogonai_proto::connections::types::v1alpha1::{HttpRequestRestrictions, ProxyBinding};

use super::completion_outbox::CompletionAuditOutbox;
use super::http_admission::HttpGrantResolver;
use super::http_effect::{ConcurrencyBudget, HttpEffect, HttpEffectBinding, HttpEffectError};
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
use super::response_policy::{ResponsePolicy, ResponsePolicyError, validate_binding_policy};
use super::{AcquisitionPort, BrokerOnlyAcquisition};
use crate::journal::RelayJournal;

mod production;

pub use production::{
    ConnectionAuditConfig, ConnectorAuthorityConfig, ConnectorAuthorityConfigError, ConnectorHistoryConfig,
    ConnectorRuntimeConfig, ProductionConnectorAdmission, ProductionRelayRuntime, RelayJournalConfig,
    RelayJournalConfigError, RelayProductionInputs, RestoreFenceConfig, RestoreFenceConfigError,
};

/// Live grant resolution, admission and revalidation state. This is
/// deliberately separate from the protected broker and journal inputs.
#[derive(Clone, Debug)]
pub struct LiveAuthorityInputs<A, R, G> {
    admission: A,
    revalidator: R,
    resolver: G,
}

impl<A, R, G> LiveAuthorityInputs<A, R, G> {
    pub fn new(admission: A, revalidator: R, resolver: G) -> Self {
        Self {
            admission,
            revalidator,
            resolver,
        }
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
    pub const fn resolver(&self) -> &G {
        &self.resolver
    }
}

/// The live authority provider. `Unwired` is the only value a deployment can
/// construct before a real provider exists, and it cannot start the relay.
#[derive(Clone, Debug)]
pub enum LiveAuthority<A, R, G> {
    Unwired,
    Connected(Box<LiveAuthorityInputs<A, R, G>>),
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

/// One relay binding and the pinned profile that owns its response policy.
#[derive(Clone, Debug)]
pub struct RelayBindingProfile {
    binding: ProxyBinding,
    profile: ProxyProfile,
    response_policy: Option<RegisteredResponsePolicy>,
}

impl RelayBindingProfile {
    #[must_use]
    pub fn new(binding: ProxyBinding, profile: ProxyProfile) -> Self {
        Self {
            binding,
            profile,
            response_policy: None,
        }
    }

    #[must_use]
    pub fn with_registered_response_policy(mut self, policy: RegisteredResponsePolicy) -> Self {
        self.response_policy = Some(policy);
        self
    }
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
    bindings: Vec<ProxyBinding>,
    profile: ProxyProfile,
    binding_profiles: Option<Vec<RelayBindingProfile>>,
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
        bindings: Vec<ProxyBinding>,
        profile: ProxyProfile,
    ) -> Self {
        Self {
            listen,
            tls,
            listener,
            tenant: tenant.into(),
            bindings,
            profile,
            binding_profiles: None,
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
    pub fn with_binding_profiles(mut self, profiles: Vec<RelayBindingProfile>) -> Self {
        self.binding_profiles = Some(profiles);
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
        let bindings: Vec<(&ProxyBinding, &ProxyProfile)> = self.binding_profiles.as_ref().map_or_else(
            || self.bindings.iter().map(|binding| (binding, &self.profile)).collect(),
            |profiles| {
                profiles
                    .iter()
                    .map(|profile| (&profile.binding, &profile.profile))
                    .collect()
            },
        );
        if bindings.is_empty() {
            return Err(RelayStartupError::MissingBindings);
        }
        for (binding, profile) in &bindings {
            let binding_origin = TrustedHttpsOrigin::parse(&binding.relay_origin)?;
            if &binding_origin != self.listener.origin() {
                return Err(RelayStartupError::OriginMismatch);
            }
            super::http_transport::validate_destination(profile, binding).map_err(RelayStartupError::Destination)?;
        }
        for (_, profile) in &bindings {
            if let Some(profile_restrictions) = profile.restrictions.as_option() {
                super::http_transport::validate_restrictions(std::slice::from_ref(profile_restrictions))
                    .map_err(RelayStartupError::Restrictions)?;
            }
        }
        super::http_transport::validate_restrictions(&self.restrictions).map_err(RelayStartupError::Restrictions)?;

        let mut effect_bindings = Vec::with_capacity(bindings.len());
        for (binding, profile) in bindings {
            let registered = self
                .binding_profiles
                .as_ref()
                .and_then(|profiles| {
                    profiles
                        .iter()
                        .find(|candidate| candidate.binding.binding_id == binding.binding_id)
                        .and_then(|candidate| candidate.response_policy.as_ref())
                })
                .or(self.response_policy.as_ref());
            let response_policy = match profile.response_policy.as_option() {
                Some(reference) => {
                    let registered = registered.ok_or(RelayStartupError::ResponsePolicyRequired)?;
                    Some(
                        ResponsePolicy::from_registration(reference, &registered.bytes)
                            .map_err(RelayStartupError::ResponsePolicy)?,
                    )
                }
                None => {
                    if registered.is_some() {
                        return Err(RelayStartupError::UnexpectedResponsePolicy);
                    }
                    None
                }
            };
            validate_binding_policy(binding, profile.response_policy.as_option(), response_policy.as_ref()).map_err(
                |error| match error {
                    ResponsePolicyError::MissingPolicy => RelayStartupError::ResponsePolicyRequired,
                    other => RelayStartupError::ResponsePolicy(other),
                },
            )?;
            let mut effect = HttpEffectBinding::new(binding.clone(), profile.clone());
            if let Some(response_policy) = response_policy {
                effect = effect.with_response_policy(response_policy);
            }
            effect_bindings.push(effect);
        }

        Ok(ValidatedRelayStartup {
            config: self,
            effect_bindings,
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
    pub fn bindings(&self) -> &[ProxyBinding] {
        &self.bindings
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
    #[error("at least one proxy binding is required")]
    MissingBindings,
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
    ResponsePolicy(#[source] ResponsePolicyError),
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
    effect_bindings: Vec<HttpEffectBinding>,
}

impl ValidatedRelayStartup {
    /// Builds the production assembly. Egress is the reviewed public-HTTPS
    /// policy, never a caller-selectable fallback.
    pub fn build<J, P, A, Q, G>(
        self,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A, G>,
    ) -> Result<RelayRuntime<J, P, A, Q, G>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
        G: HttpGrantResolver + Clone + 'static,
    {
        self.build_with_egress(EgressPolicy::reviewed(), journal, broker, authority)
    }

    #[cfg(test)]
    fn build_with_loopback_for_test<J, P, A, Q, G>(
        self,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A, G>,
    ) -> Result<RelayRuntime<J, P, A, Q, G>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
        G: HttpGrantResolver + Clone + 'static,
    {
        self.build_with_egress(EgressPolicy::loopback_fixture(), journal, broker, authority)
    }

    fn build_with_egress<J, P, A, Q, G>(
        self,
        egress: EgressPolicy,
        journal: ProtectedJournal<J>,
        broker: ProtectedBroker<P>,
        authority: LiveAuthority<Q, A, G>,
    ) -> Result<RelayRuntime<J, P, A, Q, G>, RelayStartupError>
    where
        J: RelayJournal + Clone + 'static,
        P: AcquisitionPort + 'static,
        A: HttpInvocationRevalidator + Clone + 'static,
        Q: IngressAdmissionPort + Clone + 'static,
        G: HttpGrantResolver + Clone + 'static,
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
            resolver,
        } = authority;

        let effect = HttpEffect::for_binding_profiles(
            self.effect_bindings,
            self.config.restrictions.clone(),
            egress,
            self.config.listener.limits().transport(),
            Arc::clone(&self.config.effect_concurrency),
        )?;
        let factory = RelayIngressFactory {
            journal,
            acquisition: Arc::new(broker),
            revalidator,
            authority: admission,
            resolver,
            tenant: self.config.tenant,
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
pub struct RelayRuntime<J, P, A, Q, G> {
    factory: RelayIngressFactory<J, P, A, Q, G>,
    tls: RelayTlsConfig,
    listener: HttpsListenerConfig,
    listen: std::net::SocketAddr,
    completion_audit: Option<CompletionAuditOutbox>,
}

impl<J, P, A, Q, G> RelayRuntime<J, P, A, Q, G>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
    G: HttpGrantResolver + Clone + 'static,
{
    #[must_use]
    pub const fn ingress_factory(&self) -> &RelayIngressFactory<J, P, A, Q, G> {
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

    pub async fn bind(self) -> Result<SupervisedHttpsListener<RelayIngressFactory<J, P, A, Q, G>>, RelayStartupError> {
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
pub struct RelayIngressFactory<J, P, A, Q, G> {
    journal: J,
    acquisition: Arc<P>,
    revalidator: A,
    authority: Q,
    resolver: G,
    tenant: String,
    budget: Arc<IngressBudget>,
    limits: IngressLimits,
    effect: HttpEffect,
    clock: Option<Arc<dyn TimeSource>>,
}

#[cfg(feature = "test-support")]
impl<J, P, A, Q, G> RelayIngressFactory<J, P, A, Q, G> {
    /// Build the ordinary ingress on an already bound, ephemeral fixture listener.
    pub fn for_fixture(
        tenant: String,
        journal: J,
        acquisition: P,
        authority: LiveAuthorityInputs<Q, A, G>,
        effect: HttpEffect,
    ) -> Self {
        Self {
            journal,
            acquisition: Arc::new(acquisition),
            revalidator: authority.revalidator,
            authority: authority.admission,
            resolver: authority.resolver,
            tenant,
            budget: Arc::new(IngressBudget::default()),
            limits: IngressLimits::default(),
            effect,
            clock: None,
        }
    }
}

type RelayIngress<J, P, A, Q, G> = HttpIngress<J, Arc<P>, A, HttpEffect, Q, G>;

impl<J, P, A, Q, G> std::fmt::Debug for RelayIngressFactory<J, P, A, Q, G> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RelayIngressFactory")
            .field("tenant", &self.tenant)
            .field("has_test_clock", &self.clock.is_some())
            .finish_non_exhaustive()
    }
}

impl<J, P, A, Q, G> RelayIngressFactory<J, P, A, Q, G>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
    G: HttpGrantResolver + Clone + 'static,
{
    fn build_ingress(
        &self,
        endpoint: TrustedHttpsEndpoint,
    ) -> Result<RelayIngress<J, P, A, Q, G>, RelayIngressFactoryError> {
        let mut admission = super::http_admission::HttpAdmission::with_resolver(
            self.journal.clone(),
            self.tenant.clone(),
            self.resolver.clone(),
        )?;
        if let Some(clock) = &self.clock {
            admission = admission.with_clock(Arc::clone(clock));
        }
        let executor = JournaledHttpExecutor::new(
            self.journal.clone(),
            BrokerOnlyAcquisition::new(self.acquisition.clone()),
            self.revalidator.clone(),
            self.effect.clone(),
            None::<AdmittedHttpBinding>,
            self.tenant.clone(),
        )?;
        let limits = self.limits.with_deadline_caps(self.effect.limits());
        let config = HttpIngressConfig::new(endpoint, Arc::clone(&self.budget), limits)?;
        Ok(HttpIngress::new(admission, executor, self.authority.clone(), config)?)
    }
}

impl<J, P, A, Q, G> IngressServiceFactory for RelayIngressFactory<J, P, A, Q, G>
where
    J: RelayJournal + Clone + 'static,
    P: AcquisitionPort + 'static,
    A: HttpInvocationRevalidator + Clone + 'static,
    Q: IngressAdmissionPort + Clone + 'static,
    G: HttpGrantResolver + Clone + 'static,
{
    type Service = RelayIngress<J, P, A, Q, G>;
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
