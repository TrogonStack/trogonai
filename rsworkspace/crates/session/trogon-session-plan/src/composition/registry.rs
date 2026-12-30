use std::{sync::Arc, time::Instant};

use trogon_nats::NatsToken;
use trogon_session_store::{SessionAdmissionLease, SessionKey};

use super::{
    ManagedPrimaryModelResolver, ManagedPrimaryResolver, ManagedVerifiedPlanSourceLease, ModelSelectionRuntime,
    ReadyPlanSource, VerifiedPlanSourceLease,
};
use crate::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentRevisionAuthorityLease,
    AgentRevisionHistoryConfig, AgentRevisionPlanSource, AgentRevisionReader, PlanError, PlanOwnerContext,
    RuntimePlanInterpreter,
};

/// Trusted deployment inventory for reopening a registry-backed Ready plan.
///
/// Stream configs, Session pins, interpreter and revision deadline must already
/// be independently authorized. [`RegistryReadyPlan::open`] never provisions
/// streams or issues grants from these values.
#[derive(Clone)]
pub struct RegistryReadyPlanInventory {
    pub registry: AgentRevisionHistoryConfig,
    pub artifacts: AgentConfigurationArtifactStoreConfig,
    pub key: SessionKey,
    pub plan_digest: [u8; 32],
    pub interpreter: ModelSelectionRuntime,
    pub revision_deadline: Instant,
}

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

impl<P> RegistryReadyPlan<ModelSelectionRuntime, P>
where
    P: SessionAdmissionLease,
{
    /// Reopen protected registry and configuration readers and retain live Agent
    /// revision authority under an independent model-policy lease.
    ///
    /// Refuses a dead policy before any I/O. Admits under the earlier of
    /// [`RegistryReadyPlanInventory::revision_deadline`] and the policy deadline.
    /// Opens only existing lookup readers; never provisions streams or issues grants.
    pub async fn open(
        js: &async_nats::jetstream::Context,
        inventory: &RegistryReadyPlanInventory,
        resolver: &ManagedPrimaryResolver,
        policy: P,
    ) -> Result<Self, PlanError> {
        crate::source::live(&policy)?;
        let deadline = inventory.revision_deadline.min(policy.deadline());
        if Instant::now() >= deadline {
            return Err(PlanError::AuthorityWithdrawn);
        }

        let read = async {
            let (configuration, reader) = tokio::try_join!(
                async {
                    AgentConfigurationArtifactReader::open(js, inventory.artifacts.clone())
                        .await
                        .map_err(|_| PlanError::SourceUnavailable)
                },
                async {
                    AgentRevisionReader::open(js.clone(), inventory.registry.clone())
                        .await
                        .map_err(|_| PlanError::SourceUnavailable)
                }
            )?;
            let source = AgentRevisionPlanSource::new(
                reader.with_artifact_reader(configuration),
                inventory.interpreter.clone(),
            );
            source
                .admit(resolver.project_id(), resolver.revision().clone(), deadline)
                .await
        };
        let retained = tokio::select! {
            biased;
            () = policy.withdrawn() => return Err(PlanError::AuthorityWithdrawn),
            () = tokio::time::sleep_until(deadline.into()) => return Err(PlanError::AuthorityWithdrawn),
            result = tokio::time::timeout(crate::DEFAULT_REVISION_SOURCE_READ_TIMEOUT, read) => {
                result.map_err(|_| PlanError::SourceUnavailable)??
            }
        };
        Self::new(inventory.key.clone(), inventory.plan_digest, retained, policy, resolver)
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
