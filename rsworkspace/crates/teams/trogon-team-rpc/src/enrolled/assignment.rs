//! Receiver pin: consume only an original assignment from a trusted sender.

#[cfg(test)]
mod tests;

use trogon_team_nats::TrustedTeamSessionRuntime;

use super::{TrustedPeerRun, TrustedPeerRunError, enrollment_identity};
use crate::connector::ExpectedAssignment;

impl ExpectedAssignment {
    /// Use the sender's authenticated runtime assignment. The enrolled receiver
    /// still checks live collaboration and Peer identity at prepare time.
    pub fn for_session(sender: &TrustedTeamSessionRuntime) -> Result<Self, TrustedPeerRunError> {
        sender.validate().map_err(|_| TrustedPeerRunError::Assignment)?;
        let identity = enrollment_identity(sender).map_err(|_| TrustedPeerRunError::Assignment)?;
        Ok(Self {
            sender: identity.peer_id().clone(),
            collaboration: sender.collaboration_ref.clone(),
            tenant: sender.tenant_id.clone(),
            team: sender.team_id.clone(),
        })
    }

    pub(super) fn require_scope(&self, run: &TrustedPeerRun) -> Result<(), TrustedPeerRunError> {
        if run.identity.owner().tenant().as_str() != self.tenant
            || run.team.value.as_deref() != Some(&self.team)
            || run.collaboration.as_str() != self.collaboration
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        Ok(())
    }
}
