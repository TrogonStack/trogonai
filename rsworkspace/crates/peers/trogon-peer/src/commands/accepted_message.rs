use super::domain::{MessageId, PeerId, TenantId, TrustedContent};
use super::peer_state::PeerState;
use super::{message_error::MessageError, message_values};
use trogonai_proto::peers::v1alpha1 as proto;
#[derive(Debug, Clone)]
pub struct AcceptedMessage {
    pub(crate) tenant: TenantId,
    pub(crate) recipient: PeerId,
    pub(crate) message: proto::MessageMetadata,
    pub(crate) content: TrustedContent,
}
impl AcceptedMessage {
    pub fn from_sender_history(state: &PeerState, id: &MessageId) -> Result<Self, MessageError> {
        let facts = state.facts.as_ref().ok_or(MessageError::MissingEnrollment)?;
        let entry = state
            .outbox
            .iter()
            .find(|entry| entry.message.message_id.as_deref() == Some(id.as_str()))
            .ok_or(MessageError::InvalidTransition)?;
        let parsed = message_values::outbox_entry(entry).map_err(|_| MessageError::InvalidTransition)?;
        Ok(Self {
            tenant: facts.identity().owner().tenant().clone(),
            recipient: parsed.metadata.recipient,
            message: parsed.metadata.message.clone(),
            content: parsed.metadata.content,
        })
    }
    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }
    pub fn recipient(&self) -> &PeerId {
        &self.recipient
    }
    pub fn content(&self) -> &TrustedContent {
        &self.content
    }
    pub fn metadata(&self) -> &proto::MessageMetadata {
        &self.message
    }
}
