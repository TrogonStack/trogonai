//! Authenticated pairing of independently issued launch and primary approvals
//! for one managed Team Session worker attempt.
//!
//! Callers supply both pin sets from their owners. This reader resolves the
//! protected digests through the existing launch and primary watches and keeps
//! separate live signals and deadlines. It never manufactures pins, Ready
//! objects, policy, source grants or runtime identity; those stay downstream.

mod assignment;
pub use assignment::RegistryAssignmentPins;

#[cfg(test)]
mod tests;

use std::time::Instant;

use super::{ApprovedLaunch, ApprovedPrimaryAccess, AttemptApprovals, GrantError, PrimaryAccessPins, ReadyLaunch};

fn assembly_live(live: &tokio::sync::watch::Receiver<bool>, deadline: Instant) -> Result<(), GrantError> {
    if Instant::now() >= deadline {
        return Err(GrantError::Expired);
    }
    if !*live.borrow() || live.has_changed().unwrap_or(true) {
        return Err(GrantError::Revoked);
    }
    Ok(())
}

impl AttemptApprovals {
    /// Resolve both owner approvals for this broker tenant, SessionKey and attempt.
    ///
    /// Launch and primary stay independently watched with their own deadlines.
    /// Either lookup failure or withdrawal during assembly drops the pair.
    /// Downstream Ready, policy and source verification remain the caller's job.
    pub async fn watch_worker(
        &self,
        launch: ReadyLaunch,
        primary: PrimaryAccessPins,
    ) -> Result<(ApprovedLaunch, ApprovedPrimaryAccess), GrantError> {
        if launch.tenant != self.tenant
            || primary.tenant != self.tenant
            || launch.key != primary.key
            || launch.attempt != primary.attempt
            || launch.attempt.is_empty()
        {
            return Err(GrantError::Denied);
        }

        let (approved_launch, approved_primary) =
            tokio::try_join!(self.watch_launch(launch), self.watch_primary(primary))?;
        if approved_launch.live.same_channel(&approved_primary.live) {
            return Err(GrantError::Denied);
        }
        // Fail closed if either generation withdrew while assembling the pair.
        assembly_live(&approved_launch.live, approved_launch.deadline)?;
        assembly_live(&approved_primary.live, approved_primary.deadline)?;
        Ok((approved_launch, approved_primary))
    }
}
