use super::ManagedPeerPolicy;
use trogon_decider_runtime::{AuthorizationDeniedError, CommandPrincipal, PrincipalKind};
use trogon_peer::{AcceptedMessage, CollaborationRef, PeerId, TrustedPeerOwner};

impl ManagedPeerPolicy {
    pub(super) fn require_principal(&self, principal: &CommandPrincipal) -> Result<(), AuthorizationDeniedError> {
        if principal.kind() != PrincipalKind::Agent
            || principal.id().as_str() != self.identity.owner().caller().as_str()
        {
            return Err(AuthorizationDeniedError::new("principal outside managed peer permit"));
        }
        Ok(())
    }

    pub(super) fn require_owner(&self, owner: &TrustedPeerOwner) -> Result<(), AuthorizationDeniedError> {
        if owner != self.identity.owner() {
            return Err(AuthorizationDeniedError::new("owner outside managed peer permit"));
        }
        Ok(())
    }

    pub(super) fn require_collaboration(
        &self,
        collaboration: &CollaborationRef,
    ) -> Result<(), AuthorizationDeniedError> {
        if collaboration != &self.collaboration {
            return Err(AuthorizationDeniedError::new(
                "collaboration outside managed peer permit",
            ));
        }
        Ok(())
    }

    pub(super) fn require_current_peer(&self, peer: &PeerId) -> Result<(), AuthorizationDeniedError> {
        if peer != self.identity.peer_id() {
            return Err(AuthorizationDeniedError::new("peer outside managed peer permit"));
        }
        Ok(())
    }

    pub(super) fn require_visible(&self, peer: &PeerId) -> Result<(), AuthorizationDeniedError> {
        if !self.is_visible(peer) {
            return Err(AuthorizationDeniedError::new("destination outside managed peer permit"));
        }
        Ok(())
    }

    pub(super) fn require_readable(&self, peer: &PeerId) -> Result<(), AuthorizationDeniedError> {
        if peer == self.identity.peer_id() || self.is_visible(peer) {
            return Ok(());
        }
        Err(AuthorizationDeniedError::new("peer outside managed peer permit"))
    }

    pub(super) fn require_sender_evidence(
        &self,
        principal: &CommandPrincipal,
        evidence: &AcceptedMessage,
    ) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        if evidence.tenant() != self.identity.owner().tenant() {
            return Err(AuthorizationDeniedError::new("tenant outside managed peer permit"));
        }
        let metadata = evidence.metadata();
        if metadata.collaboration_ref.as_deref() != Some(self.collaboration.as_str()) {
            return Err(AuthorizationDeniedError::new(
                "collaboration outside managed peer permit",
            ));
        }
        if metadata.sender_peer_id.as_deref() != Some(self.identity.peer_id().as_str()) {
            return Err(AuthorizationDeniedError::new("sender outside managed peer permit"));
        }
        self.require_visible(evidence.recipient())?;
        Ok(())
    }
}
