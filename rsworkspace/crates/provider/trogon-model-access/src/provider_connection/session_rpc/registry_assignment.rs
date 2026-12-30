//! Reopen a registry-backed Session under independently issued source grants.

use std::sync::Arc;

use trogon_session_plan::{ReadyPlanOwners, RegistryReadyPlan, RuntimePlanInterpreter, ScopedSessionSource};
use trogon_session_store::SessionAdmissionLease;

use super::{BoundHost, ManagedAssignment};
pub use crate::provider_connection::validation::session::RegistryAssignmentPins;
use crate::provider_connection::validation::session::{ApprovalLease, AttemptApprovals, GrantError, TurnHost};

/// Registry and caller authority retained by [`AttemptApprovals::watch_plan_sources`].
pub type RegistryOwners<I, P> = ReadyPlanOwners<ScopedSessionSource<ApprovalLease>, RegistryReadyPlan<I, P>>;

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
        pins.validate_principals(&host.outcome_writer)?;
        if pins.access.driver != host.installed_driver || pins.access.audience != host.audience {
            return Err(GrantError::Denied);
        }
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
