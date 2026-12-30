//! Reopen a registry-backed Session under independently issued source grants.

use std::sync::Arc;

use trogon_identity_types::PrincipalKind;
use trogon_session_plan::{ReadyPlanOwners, RegistryReadyPlan, RuntimePlanInterpreter, ScopedSessionSource};
use trogon_session_store::SessionAdmissionLease;

use super::{BoundHost, ManagedAssignment};
use crate::provider_connection::validation::session::{
    ApprovalLease, AttemptApprovals, GrantError, PrimaryAccessPins, ReadyLaunch, SourceAccessPins,
    SupervisedSessionScope, TurnHost,
};

/// Registry and caller authority retained by [`AttemptApprovals::watch_plan_sources`].
pub type RegistryOwners<I, P> = ReadyPlanOwners<ScopedSessionSource<ApprovalLease>, RegistryReadyPlan<I, P>>;

/// Trusted deployment inventory for one Session attempt.
#[derive(Clone)]
pub struct RegistryAssignmentPins {
    pub scope: SupervisedSessionScope,
    pub launch: ReadyLaunch,
    pub access: PrimaryAccessPins,
    /// One distinct grant ID per principal, in any order. Source grants
    /// bind the Session and plan across attempts.
    pub sources: [SourceAccessPins; 3],
}

impl<I, P> ManagedAssignment<RegistryOwners<I, P>>
where
    I: RuntimePlanInterpreter,
    P: SessionAdmissionLease,
{
    /// Bind the supervisor, signed-in reader and separate outcome writer to
    /// the same retained plan. Use a read-only approval connection. This
    /// opens source watches only. [`super::SessionStorage::attach_managed_worker`]
    /// watches the launch and primary approvals before opening the Session.
    pub async fn from_registry(
        pins: RegistryAssignmentPins,
        approvals: AttemptApprovals,
        plan: RegistryReadyPlan<I, P>,
        host: TurnHost,
        guest: BoundHost,
    ) -> Result<Self, GrantError> {
        pins.validate(&host)?;
        // watch_plan_sources checks every grant against the approval tenant
        // and the registry's Session key and plan digest before reading.
        let owners = Arc::new(approvals.watch_plan_sources(plan, &pins.sources).await?);
        Ok(Self {
            scope: pins.scope,
            launch: pins.launch,
            access: pins.access,
            approvals,
            owners,
            host,
            guest,
            #[cfg(test)]
            turn_transport: None,
        })
    }
}

impl RegistryAssignmentPins {
    fn validate(&self, host: &TurnHost) -> Result<(), GrantError> {
        let Self {
            scope,
            launch,
            access,
            sources,
        } = self;
        if launch.attempt.is_empty()
            || launch.tenant != scope.tenant
            || launch.key != scope.key
            || access.tenant != scope.tenant
            || access.key != scope.key
            || access.attempt != launch.attempt
            || access.driver != host.installed_driver
            || access.audience != host.audience
            || sources.iter().any(|source| {
                source.tenant != scope.tenant || source.key != scope.key || source.plan_digest != access.plan_digest
            })
        {
            return Err(GrantError::Denied);
        }

        let executor = &scope.caller;
        let reader = &access.reader;
        let outcome = &host.outcome_writer;
        let [a, b, c] = sources;
        if executor.kind() != PrincipalKind::Service
            || reader.kind() != PrincipalKind::Person
            || outcome.kind() != PrincipalKind::Service
            || outcome == executor
            || a.grant_id == b.grant_id
            || b.grant_id == c.grant_id
            || c.grant_id == a.grant_id
            || ![executor, reader, outcome]
                .into_iter()
                .all(|caller| sources.iter().any(|source| &source.caller == caller))
        {
            return Err(GrantError::Denied);
        }
        Ok(())
    }
}
