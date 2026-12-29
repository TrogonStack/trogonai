use futures_util::future::try_join_all;
use trogon_session_plan::{
    MAX_SCOPED_SOURCE_GRANTS, ReadyPlanOwners, RegistryReadyPlan, RuntimePlanInterpreter, ScopedSessionSource,
};
use trogon_session_store::SessionAdmissionLease;

use super::super::ApprovalLease;
use super::{AttemptApprovals, GrantError, SourceAccessPins};

impl AttemptApprovals {
    /// Bind independently supplied grant coordinates to the retained plan.
    /// A failed lookup drops all watches acquired for this call.
    pub async fn watch_plan_sources<I: RuntimePlanInterpreter, P: SessionAdmissionLease>(
        &self,
        plan: RegistryReadyPlan<I, P>,
        grants: &[SourceAccessPins],
    ) -> Result<ReadyPlanOwners<ScopedSessionSource<ApprovalLease>, RegistryReadyPlan<I, P>>, GrantError> {
        if grants.is_empty()
            || grants.len() > MAX_SCOPED_SOURCE_GRANTS
            || grants.iter().any(|pins| {
                pins.tenant != self.tenant || &pins.key != plan.key() || &pins.plan_digest != plan.plan_digest()
            })
        {
            return Err(GrantError::Denied);
        }
        let leases = try_join_all(grants.iter().map(|pins| async {
            self.watch_source(pins.clone())
                .await?
                .into_authorized(&self.tenant, plan.key(), plan.plan_digest())
        }))
        .await?;
        let source = ScopedSessionSource::new(plan.key().clone(), leases).map_err(|_| GrantError::Denied)?;
        plan.with_source(source).map_err(|_| GrantError::Revoked)
    }
}
