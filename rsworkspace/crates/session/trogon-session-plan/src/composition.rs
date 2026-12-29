mod managed;
mod primary;
mod registry;
mod runtime;
mod scoped;
mod turn;
pub use managed::{ManagedPrimaryModelResolver, ManagedVerifiedPlanSourceLease};
pub use primary::ManagedPrimaryResolver;
pub use registry::RegistryReadyPlan;
pub use runtime::ModelSelectionRuntime;
pub use scoped::{MAX_SCOPED_SOURCE_GRANTS, ScopedSessionSource};
pub use turn::{ManagedTurnOwners, ManagedTurnPinParts, ManagedTurnPins, SealedTurnOutcomeEvidence};

use std::{future::Future, sync::Arc, time::Instant};

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_store::{SessionAdmissionLease, SessionKey};

use crate::{
    decoder::DecodedPlan,
    error::PlanError,
    owner::{DelegationOwnerContext, PlanOwnerContext, PlanOwners, PlanSourceLease, RuntimePlanInterpreter},
    wire::{agent, session},
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanOwnerConfigError {
    #[error("the {0} owner is bound to a different Session namespace")]
    NamespaceMismatch(&'static str),
}

/// Authenticates the caller's current Session source authority.
pub trait SessionSourceAuthority: Send + Sync {
    type Lease: SessionAdmissionLease;

    fn namespace(&self) -> &NatsToken;

    fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> impl Future<Output = Result<Self::Lease, PlanError>> + Send;
}

/// Loads the authenticated original Agent revision and configuration for a plan.
pub trait ReadyPlanSource: Send + Sync {
    type Lease: PlanSourceLease;

    fn namespace(&self) -> &NatsToken;

    fn admit_plan(&self, context: PlanOwnerContext<'_>) -> impl Future<Output = Result<Self::Lease, PlanError>> + Send;
}

/// Authorizes a delegation under current policy and returns the retained policy lease.
pub trait DelegationAuthority: Send + Sync {
    type Lease: SessionAdmissionLease;

    fn namespace(&self) -> &NatsToken;

    fn authorize_delegation(
        &self,
        context: DelegationOwnerContext<'_>,
    ) -> impl Future<Output = Result<Self::Lease, PlanError>> + Send;
}

/// The narrow Broker-facing composition. It serves Ready plan verification and
/// refuses delegation rather than borrowing a different authority shape.
pub struct ReadyPlanOwners<S, P> {
    namespace: NatsToken,
    source: Arc<S>,
    plans: Arc<P>,
}

impl<S, P> Clone for ReadyPlanOwners<S, P> {
    fn clone(&self) -> Self {
        Self {
            namespace: self.namespace.clone(),
            source: Arc::clone(&self.source),
            plans: Arc::clone(&self.plans),
        }
    }
}

impl<S, P> ReadyPlanOwners<S, P>
where
    S: SessionSourceAuthority,
    P: ReadyPlanSource,
{
    pub fn new(namespace: NatsToken, source: Arc<S>, plans: Arc<P>) -> Result<Self, PlanOwnerConfigError> {
        if source.namespace() != &namespace {
            return Err(PlanOwnerConfigError::NamespaceMismatch("source"));
        }
        if plans.namespace() != &namespace {
            return Err(PlanOwnerConfigError::NamespaceMismatch("plan"));
        }
        Ok(Self {
            namespace,
            source,
            plans,
        })
    }

    pub fn namespace(&self) -> &NatsToken {
        &self.namespace
    }

    fn require_namespace(&self, namespace: &NatsToken) -> Result<(), PlanError> {
        if namespace != &self.namespace {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(())
    }
}

impl<S, P> PlanOwners for ReadyPlanOwners<S, P>
where
    S: SessionSourceAuthority,
    P: ReadyPlanSource,
{
    type SourceLease = S::Lease;
    type PlanLease = P::Lease;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        self.require_namespace(key.namespace())?;
        let lease = self.source.authorize_source(caller, key).await?;
        crate::source::live(&lease)?;
        Ok(lease)
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        let PlanOwnerContext { caller, key, plan } = context;
        self.require_namespace(key.namespace())?;
        let lease = self.plans.admit_plan(PlanOwnerContext { caller, key, plan }).await?;
        verify_plan_lease(key, plan, &lease)?;
        Ok(lease)
    }

    async fn authorize_delegation(&self, _context: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

/// Full composition for hosts that also have a real delegation policy owner.
pub struct PlanOwnerSet<S, P, D> {
    namespace: NatsToken,
    source: Arc<S>,
    plans: Arc<P>,
    delegations: Arc<D>,
}

impl<S, P, D> Clone for PlanOwnerSet<S, P, D> {
    fn clone(&self) -> Self {
        Self {
            namespace: self.namespace.clone(),
            source: Arc::clone(&self.source),
            plans: Arc::clone(&self.plans),
            delegations: Arc::clone(&self.delegations),
        }
    }
}

impl<S, P, D> PlanOwnerSet<S, P, D>
where
    S: SessionSourceAuthority,
    P: ReadyPlanSource,
    D: DelegationAuthority<Lease = S::Lease>,
{
    pub fn new(
        namespace: NatsToken,
        source: Arc<S>,
        plans: Arc<P>,
        delegations: Arc<D>,
    ) -> Result<Self, PlanOwnerConfigError> {
        if source.namespace() != &namespace {
            return Err(PlanOwnerConfigError::NamespaceMismatch("source"));
        }
        if plans.namespace() != &namespace {
            return Err(PlanOwnerConfigError::NamespaceMismatch("plan"));
        }
        if delegations.namespace() != &namespace {
            return Err(PlanOwnerConfigError::NamespaceMismatch("delegation"));
        }
        Ok(Self {
            namespace,
            source,
            plans,
            delegations,
        })
    }

    pub fn namespace(&self) -> &NatsToken {
        &self.namespace
    }
}

impl<S, P, D> PlanOwners for PlanOwnerSet<S, P, D>
where
    S: SessionSourceAuthority,
    P: ReadyPlanSource,
    D: DelegationAuthority<Lease = S::Lease>,
{
    type SourceLease = S::Lease;
    type PlanLease = P::Lease;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        if key.namespace() != &self.namespace {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.source.authorize_source(caller, key).await?;
        crate::source::live(&lease)?;
        Ok(lease)
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        let PlanOwnerContext { caller, key, plan } = context;
        if key.namespace() != &self.namespace {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.plans.admit_plan(PlanOwnerContext { caller, key, plan }).await?;
        verify_plan_lease(key, plan, &lease)?;
        Ok(lease)
    }

    async fn authorize_delegation(&self, context: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        if context.parent_key.namespace() != &self.namespace || context.child_key.namespace() != &self.namespace {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.delegations.authorize_delegation(context).await?;
        crate::source::live(&lease)?;
        Ok(lease)
    }
}

fn verify_plan_identity<L: PlanSourceLease>(key: &SessionKey, plan: &DecodedPlan, lease: &L) -> Result<(), PlanError> {
    let value = plan.value();
    if value.candidate.is_set() {
        return Err(PlanError::UnsupportedRuntime);
    }
    if value.session_id.as_deref() != Some(key.session_id())
        || value.agent_revision.as_option() != Some(lease.revision())
        || value.project_id.value != lease.project_id()
        || value.candidate.as_option() != lease.candidate()
    {
        return Err(PlanError::OriginalSourceMismatch);
    }
    let revision = lease.revision();
    let configuration = revision
        .configuration
        .as_option()
        .ok_or(PlanError::OriginalSourceMismatch)?;
    if value.effective_configuration.as_option() != Some(configuration) {
        return Err(PlanError::OriginalSourceMismatch);
    }
    Ok(())
}

fn verify_plan_lease<L: PlanSourceLease>(key: &SessionKey, plan: &DecodedPlan, lease: &L) -> Result<(), PlanError> {
    crate::source::live(lease)?;
    verify_plan_identity(key, plan, lease)?;
    let configuration = &lease.revision().configuration;
    let digest = configuration
        .configuration_digest
        .as_option()
        .ok_or(PlanError::OriginalSourceMismatch)?;
    let original = lease.original_configuration()?;
    if digest.algorithm != "sha256" || digest.value.as_slice() != Sha256::digest(original).as_slice() {
        return Err(PlanError::OriginalSourceMismatch);
    }
    crate::source::live(lease)
}

/// Retains independent authority leases as one narrowing lease.
pub struct CombinedLease<A, B> {
    first: A,
    second: B,
}

impl<A: Clone, B: Clone> Clone for CombinedLease<A, B> {
    fn clone(&self) -> Self {
        Self {
            first: self.first.clone(),
            second: self.second.clone(),
        }
    }
}

impl<A, B> CombinedLease<A, B> {
    pub fn new(first: A, second: B) -> Self {
        Self { first, second }
    }
}

impl<A, B> SessionAdmissionLease for CombinedLease<A, B>
where
    A: SessionAdmissionLease,
    B: SessionAdmissionLease,
{
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        self.first.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        self.second.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        let now = Instant::now();
        if now >= self.first.deadline() || now >= self.second.deadline() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.first.deadline().min(self.second.deadline())
    }

    async fn withdrawn(&self) {
        tokio::select! {
            () = self.first.withdrawn() => {}
            () = self.second.withdrawn() => {}
        }
    }
}

/// Owner-produced plan lease. Construction checks the original configuration
/// digest and runtime registration; the original bytes and interpreter remain
/// available only while the retained authority lease is live.
#[derive(Clone)]
pub struct VerifiedPlanSourceLease<L, I> {
    authority: L,
    revision: agent::AgentRevisionRef,
    original_configuration: Vec<u8>,
    candidate: Option<session::CandidateRef>,
    project_id: String,
    interpreter: I,
}

impl<L, I> VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    pub fn new(
        authority: L,
        revision: agent::AgentRevisionRef,
        original_configuration: Vec<u8>,
        candidate: Option<session::CandidateRef>,
        project_id: String,
        interpreter: I,
    ) -> Result<Self, PlanError> {
        if revision.agent_id.is_empty() || revision.revision_number == 0 {
            return Err(PlanError::InvalidPlan);
        }
        if project_id.is_empty() {
            return Err(PlanError::InvalidPlan);
        }
        if original_configuration.is_empty()
            || original_configuration.len() > crate::artifact::MAX_AGENT_CONFIGURATION_BYTES
        {
            return Err(PlanError::Limit);
        }
        let configuration = revision.configuration.as_option().ok_or(PlanError::InvalidPlan)?;
        let digest = configuration
            .configuration_digest
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        if digest.algorithm != "sha256" || digest.value.as_slice() != Sha256::digest(&original_configuration).as_slice()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let decoded =
            agent::AgentConfiguration::decode_from_slice(&original_configuration).map_err(|_| PlanError::Wire)?;
        if decoded.contract_version != 1 {
            return Err(PlanError::UnsupportedContract);
        }
        if decoded.runtime.as_option() != Some(interpreter.implementation()) {
            return Err(PlanError::UnsupportedRuntime);
        }
        let settings = decoded.settings.as_option().ok_or(PlanError::OriginalSourceMismatch)?;
        if settings.type_url != interpreter.settings_type_url() {
            return Err(PlanError::UnsupportedRuntime);
        }
        if Instant::now() >= authority.deadline() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        authority.require_live().map_err(|_| PlanError::AuthorityWithdrawn)?;
        Ok(Self {
            authority,
            revision,
            original_configuration,
            candidate,
            project_id,
            interpreter,
        })
    }
}

impl<L, I> SessionAdmissionLease for VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        self.authority
            .require_live()
            .map_err(|_| PlanError::AuthorityWithdrawn)?;
        if Instant::now() >= self.authority.deadline() {
            return Err(PlanError::AuthorityWithdrawn);
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.authority.deadline()
    }

    async fn withdrawn(&self) {
        self.authority.withdrawn().await;
    }
}

impl<L, I> PlanSourceLease for VerifiedPlanSourceLease<L, I>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
{
    fn revision(&self) -> &agent::AgentRevisionRef {
        &self.revision
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.require_live()?;
        Ok(&self.original_configuration)
    }

    fn candidate(&self) -> Option<&session::CandidateRef> {
        self.candidate.as_ref()
    }

    fn project_id(&self) -> &str {
        &self.project_id
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        &self.interpreter
    }
}
