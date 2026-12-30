//! Reopen a registry-backed Ready plan under a live primary approval watch.

use async_nats::jetstream::Context;
use trogon_session_plan::{
    ManagedPrimaryResolver, ModelSelectionRuntime, PlanError, RegistryReadyPlan, RegistryReadyPlanInventory,
};
use trogon_session_store::SessionAdmissionLease;

use super::super::ApprovalLease;
use super::{AttemptApprovals, GrantError, RegistryAssignmentPins};

impl AttemptApprovals {
    /// Reopen protected registry readers under a fresh primary approval watch.
    ///
    /// Checks every assignment and inventory pin against this broker tenant before
    /// any JetStream I/O. Watches the primary decision once, acquires one lease from
    /// that live generation without rematching across the open await, then calls
    /// [`RegistryReadyPlan::open`] with the restricted registry context. Withdrawal
    /// during open fails closed. Never provisions streams or issues grants.
    pub async fn reopen_registry_plan(
        &self,
        js: &Context,
        pins: &RegistryAssignmentPins,
        outcome_writer: &trogon_identity_types::SubjectPrincipal,
        inventory: &RegistryReadyPlanInventory,
        resolver: &ManagedPrimaryResolver,
    ) -> Result<RegistryReadyPlan<ModelSelectionRuntime, ApprovalLease>, GrantError> {
        self.validate_registry_plan(pins, outcome_writer, inventory, resolver)?;
        // Keep the watched primary through open so its generation cannot reset.
        let primary = self.watch_primary(pins.access.clone()).await?;
        let policy = ApprovalLease::retain(primary.live, primary.deadline);
        policy.require_live().map_err(|_| GrantError::Revoked)?;
        RegistryReadyPlan::open(js, inventory, resolver, policy)
            .await
            .map_err(plan_open_error)
    }

    pub(in crate::provider_connection) fn validate_registry_plan(
        &self,
        pins: &RegistryAssignmentPins,
        outcome_writer: &trogon_identity_types::SubjectPrincipal,
        inventory: &RegistryReadyPlanInventory,
        resolver: &ManagedPrimaryResolver,
    ) -> Result<(), GrantError> {
        pins.validate_principals(outcome_writer)?;
        let route = resolver.route();
        if pins.scope.tenant != self.tenant
            || inventory.key != pins.scope.key
            || inventory.plan_digest != pins.access.plan_digest
            || route.driver.as_option() != Some(&pins.access.driver)
            || route.provider_model.value != pins.access.model
        {
            return Err(GrantError::Denied);
        }
        Ok(())
    }
}

fn plan_open_error(error: PlanError) -> GrantError {
    match error {
        PlanError::AuthorityWithdrawn => GrantError::Revoked,
        PlanError::SourceUnavailable => GrantError::Unavailable,
        PlanError::UnsupportedContract
        | PlanError::DigestMismatch
        | PlanError::Wire
        | PlanError::Limit
        | PlanError::InvalidPlan
        | PlanError::OriginalSourceMismatch
        | PlanError::UnsupportedRuntime
        | PlanError::Variables => GrantError::Denied,
    }
}
