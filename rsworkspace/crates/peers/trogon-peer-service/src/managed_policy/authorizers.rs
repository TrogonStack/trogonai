use crate::peer_access::PeerAccess;
use crate::peer_operation::PeerOperation;
use trogon_decider_runtime::{AuthorizationDeniedError, CommandAuthorizer, CommandPrincipal};
use trogon_peer::{
    AcknowledgeBatch, Attach, Detach, DisposeMessage, Enroll, Heartbeat, IntakeMessage, PrepareBatch, ReserveTurn,
    SendMessage, SettleMessage,
};

use super::ManagedPeerPolicy;

impl CommandAuthorizer<Enroll> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &Enroll) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        if command.identity() != &self.identity {
            return Err(AuthorizationDeniedError::new("identity outside managed peer permit"));
        }
        self.require_collaboration(command.collaboration())
    }
}

impl CommandAuthorizer<Attach> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &Attach) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        if command.identity() != &self.identity {
            return Err(AuthorizationDeniedError::new("identity outside managed peer permit"));
        }
        self.require_collaboration(command.collaboration())
    }
}

impl CommandAuthorizer<Heartbeat> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &Heartbeat) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())
    }
}

impl CommandAuthorizer<Detach> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &Detach) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())
    }
}

impl CommandAuthorizer<PeerAccess> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &PeerAccess) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        match command.operation() {
            PeerOperation::ReadPeer => self.require_readable(command.peer()),
            PeerOperation::Heartbeat
            | PeerOperation::Detach
            | PeerOperation::Send
            | PeerOperation::Status
            | PeerOperation::Prepare
            | PeerOperation::Acknowledge
            | PeerOperation::Roster
            | PeerOperation::Cancel
            | PeerOperation::Reconcile => self.require_current_peer(command.peer()),
        }
    }
}

impl CommandAuthorizer<SendMessage> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &SendMessage) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())?;
        self.require_collaboration(command.collaboration())?;
        self.require_visible(command.recipient())
    }
}

impl CommandAuthorizer<PrepareBatch> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &PrepareBatch) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())
    }
}

impl CommandAuthorizer<ReserveTurn> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &ReserveTurn) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())
    }
}

impl CommandAuthorizer<AcknowledgeBatch> for ManagedPeerPolicy {
    fn authorize(
        &self,
        principal: &CommandPrincipal,
        command: &AcknowledgeBatch,
    ) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        self.require_owner(command.owner())?;
        self.require_current_peer(command.attachment().peer_id())
    }
}

impl CommandAuthorizer<IntakeMessage> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &IntakeMessage) -> Result<(), AuthorizationDeniedError> {
        // Sender reconciliation intakes on the recipient stream under the sender permit.
        self.require_sender_evidence(principal, command.evidence())
    }
}

impl CommandAuthorizer<DisposeMessage> for ManagedPeerPolicy {
    fn authorize(
        &self,
        principal: &CommandPrincipal,
        command: &DisposeMessage,
    ) -> Result<(), AuthorizationDeniedError> {
        // Sender reconciliation disposes on the recipient stream under the sender permit.
        self.require_sender_evidence(principal, command.evidence())
    }
}

impl CommandAuthorizer<SettleMessage> for ManagedPeerPolicy {
    fn authorize(&self, principal: &CommandPrincipal, command: &SettleMessage) -> Result<(), AuthorizationDeniedError> {
        self.require_principal(principal)?;
        if command.evidence().tenant() != self.identity.owner().tenant() {
            return Err(AuthorizationDeniedError::new("tenant outside managed peer permit"));
        }
        self.require_current_peer(command.sender())?;
        let recipient = command
            .evidence()
            .receipt()
            .recipient_peer_id
            .as_deref()
            .ok_or_else(|| AuthorizationDeniedError::new("destination outside managed peer permit"))?;
        if !self.visible.iter().any(|peer| peer.as_str() == recipient) {
            return Err(AuthorizationDeniedError::new("destination outside managed peer permit"));
        }
        Ok(())
    }
}
