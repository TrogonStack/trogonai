use super::domain::{MessageId, PeerId, TenantId};
use super::message_error::MessageError;
use super::state::PeerState;
use trogonai_proto::peers::v1alpha1 as proto;
#[derive(Debug, Clone)]
pub struct AuthoritativeReceipt {
    pub(crate) tenant: TenantId,
    pub(crate) sender: PeerId,
    pub(crate) receipt: proto::RecipientReceipt,
}
impl AuthoritativeReceipt {
    pub fn from_recipient_history(state: &PeerState, id: &MessageId) -> Result<Self, MessageError> {
        let receipt = state
            .dispositions
            .iter()
            .find(|r| r.message_id.as_deref() == Some(id.as_str()))
            .ok_or(MessageError::InvalidTransition)?;
        let facts = state.facts.as_ref().ok_or(MessageError::MissingEnrollment)?;
        let entry = state.inbox.iter().find(|e| e.message.message_id == receipt.message_id);
        let sender = receipt
            .sender_peer_id
            .as_deref()
            .or_else(|| entry.and_then(|entry| entry.message.sender_peer_id.as_deref()))
            .ok_or(MessageError::InvalidTransition)?;
        let sender = PeerId::parse(sender)?;
        let mut receipt = receipt.clone();
        receipt.sender_peer_id = Some(sender.to_string());
        Ok(Self {
            tenant: facts.identity().owner().tenant().clone(),
            sender,
            receipt,
        })
    }
    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }
    pub fn receipt(&self) -> &proto::RecipientReceipt {
        &self.receipt
    }
}
