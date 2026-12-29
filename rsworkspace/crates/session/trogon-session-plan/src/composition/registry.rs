use std::sync::Arc;
use trogon_nats::NatsToken;
use trogon_session_store::{SessionAdmissionLease, SessionKey};

use super::{ManagedPrimaryModelResolver, ManagedVerifiedPlanSourceLease, ReadyPlanSource, VerifiedPlanSourceLease};
use crate::{AgentRevisionAuthorityLease, PlanError, PlanOwnerContext, RuntimePlanInterpreter};

/// One independently authorized Session plan and its original registry and model leases.
/// Pair this with a separate caller authority in [`super::ReadyPlanOwners`].
pub struct RegistryReadyPlan<I, P> {
    key: SessionKey,
    digest: [u8; 32],
    lease: ManagedVerifiedPlanSourceLease<AgentRevisionAuthorityLease, I, P>,
}

impl<I, P> RegistryReadyPlan<I, P>
where
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    /// Bind one trusted Session key to retained registry and model-policy decisions.
    ///
    /// `retained` must be the live result of
    /// [`crate::AgentRevisionPlanSource::admit`] for the independently authorized
    /// project and revision. `policy` and `resolver` supply the model decision.
    /// Take the digest from the authorized execution inventory before opening history.
    pub fn new(
        key: SessionKey,
        digest: [u8; 32],
        retained: VerifiedPlanSourceLease<AgentRevisionAuthorityLease, I>,
        policy: P,
        resolver: &impl ManagedPrimaryModelResolver,
    ) -> Result<Self, PlanError> {
        let lease = ManagedVerifiedPlanSourceLease::new(retained, policy, resolver)?;
        crate::source::live(&lease)?;
        Ok(Self { key, digest, lease })
    }

    /// The independently approved coordinates used to look up caller grants.
    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn plan_digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Pair the retained plan with principal grants for the same Session.
    pub fn with_source<L: SessionAdmissionLease + Clone>(
        self,
        source: super::ScopedSessionSource<L>,
    ) -> Result<super::ReadyPlanOwners<super::ScopedSessionSource<L>, Self>, PlanError> {
        if source.key() != &self.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        crate::source::live(&self.lease)?;
        Ok(super::ReadyPlanOwners {
            namespace: self.key.namespace().clone(),
            source: Arc::new(source),
            plans: Arc::new(self),
        })
    }
}

impl<I, P> ReadyPlanSource for RegistryReadyPlan<I, P>
where
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    type Lease = ManagedVerifiedPlanSourceLease<AgentRevisionAuthorityLease, I, P>;

    fn namespace(&self) -> &NatsToken {
        self.key.namespace()
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::Lease, PlanError> {
        if context.key != &self.key || context.plan.digest() != &self.digest {
            return Err(PlanError::OriginalSourceMismatch);
        }
        super::verify_plan_identity(context.key, context.plan, &self.lease)?;
        crate::source::live(&self.lease)?;
        Ok(self.lease.clone())
    }
}
