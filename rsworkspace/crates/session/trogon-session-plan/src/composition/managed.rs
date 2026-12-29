use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};

use trogon_session_store::SessionAdmissionLease;

use super::{CombinedLease, VerifiedPlanSourceLease};
use crate::{
    ManagedPlanSourceLease, PlanError, PlanSourceLease, RegisteredPlanDecoder, RuntimePlanInterpreter,
    wire::{agent, plan, session},
};

/// Projects the managed primary model from authenticated original settings.
///
/// The resolver must not consult a proposed Session plan. It binds selection and
/// route pins to the exact Agent revision, project and configuration the source
/// lease already authenticated.
pub trait ManagedPrimaryModelResolver: Send + Sync {
    fn resolve_primary(
        &self,
        original: &agent::AgentConfiguration,
        revision: &agent::AgentRevisionRef,
        project_id: &str,
    ) -> Result<plan::ResolvedModel, PlanError>;
}

/// Bind a managed primary model to its original Agent configuration.
///
/// Combines a [`VerifiedPlanSourceLease`] for the original Agent revision and
/// runtime with a separate revocable model-policy [`SessionAdmissionLease`] and
/// the independently resolved primary model. Construction refuses candidates and
/// requires an explicit projection from the authenticated original settings.
pub struct ManagedVerifiedPlanSourceLease<L, I, P> {
    // Several leases can coexist in a single nested Session future.
    inner: Arc<ManagedSource<L, I, P>>,
}

impl<L, I, P> Clone for ManagedVerifiedPlanSourceLease<L, I, P> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct ManagedSource<L, I, P> {
    leases: CombinedLease<VerifiedPlanSourceLease<L, I>, P>,
    original: agent::AgentConfiguration,
    primary: plan::ResolvedModel,
}

impl<L, I, P> ManagedVerifiedPlanSourceLease<L, I, P>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    /// Bind a verified Agent source to an independent model-policy lease.
    ///
    /// `resolver` must project the primary model from the retained original
    /// settings under current catalog and credential policy. The proposed
    /// Session plan is not an input.
    pub fn new(
        source: VerifiedPlanSourceLease<L, I>,
        policy: P,
        resolver: &impl ManagedPrimaryModelResolver,
    ) -> Result<Self, PlanError> {
        if source.candidate().is_some() {
            return Err(PlanError::UnsupportedRuntime);
        }
        let leases = CombinedLease::new(source, policy);
        leases.require_live()?;
        // Apply the same ambiguity checks as admission before invoking the model owner.
        let decoder = managed_decoder()?;
        let source = &leases.first;
        let original = decoder.decode_agent_configuration(source.original_configuration()?)?;
        let primary = resolver.resolve_primary(&original, source.revision(), source.project_id())?;
        leases.require_live()?;
        Ok(Self {
            inner: Arc::new(ManagedSource {
                leases,
                original,
                primary,
            }),
        })
    }
}

impl<L, I, P> SessionAdmissionLease for ManagedVerifiedPlanSourceLease<L, I, P>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        self.inner.leases.require_live()
    }

    fn deadline(&self) -> Instant {
        self.inner.leases.deadline()
    }

    async fn withdrawn(&self) {
        self.inner.leases.withdrawn().await;
    }
}

impl<L, I, P> PlanSourceLease for ManagedVerifiedPlanSourceLease<L, I, P>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    fn revision(&self) -> &agent::AgentRevisionRef {
        self.inner.leases.first.revision()
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.require_live()?;
        self.inner.leases.first.original_configuration()
    }

    fn candidate(&self) -> Option<&session::CandidateRef> {
        None
    }

    fn project_id(&self) -> &str {
        self.inner.leases.first.project_id()
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        self.inner.leases.first.interpreter()
    }
}

impl<L, I, P> ManagedPlanSourceLease for ManagedVerifiedPlanSourceLease<L, I, P>
where
    L: SessionAdmissionLease,
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    fn primary_model(&self, original: &agent::AgentConfiguration) -> Result<plan::ResolvedModel, PlanError> {
        self.require_live()?;
        // The source verified the digest against the original wire bytes.
        // A valid protobuf may re-encode with a different field order.
        if original != &self.inner.original {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(self.inner.primary.clone())
    }
}

pub(super) fn managed_decoder() -> Result<&'static RegisteredPlanDecoder, PlanError> {
    static DECODER: OnceLock<Result<RegisteredPlanDecoder, PlanError>> = OnceLock::new();
    DECODER
        .get_or_init(|| RegisteredPlanDecoder::managed(RegisteredPlanDecoder::managed_primary_contract()))
        .as_ref()
        .map_err(Clone::clone)
}
