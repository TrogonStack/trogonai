use super::MessageError;
use super::authoritative_receipt::AuthoritativeReceipt;
use super::domain::*;
use super::state::PeerState;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_peers_proto::v1alpha1::PeerEvent;
#[derive(Debug, Clone)]
pub struct SettleMessage {
    evidence: AuthoritativeReceipt,
}
impl SettleMessage {
    pub fn sender(&self) -> &PeerId {
        &self.evidence.sender
    }
    pub fn evidence(&self) -> &AuthoritativeReceipt {
        &self.evidence
    }
    pub fn new(sender: &PeerId, evidence: AuthoritativeReceipt) -> Result<Self, MessageError> {
        if sender != &evidence.sender {
            return Err(MessageError::Conflict);
        }
        Ok(Self { evidence })
    }
}
impl Decider for SettleMessage {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = MessageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &PeerId {
        &self.evidence.sender
    }
    fn decide(state: Active<PeerState>, command: &Self) -> Result<Decision<Self>, MessageError> {
        let identity = state.facts.as_ref().ok_or(MessageError::MissingEnrollment)?.identity();
        if identity.peer_id() != command.sender() {
            return Err(MessageError::RecipientMismatch);
        }
        if identity.owner().tenant() != &command.evidence.tenant {
            return Err(MessageError::TenantMismatch);
        }
        let receipt = &command.evidence.receipt;
        let entry = state
            .outbox
            .iter()
            .find(|e| e.message.message_id == receipt.message_id)
            .ok_or(MessageError::MessageNotFound)?;
        if !super::message_rules::receipt_matches_message(receipt, &entry.message) {
            return Err(MessageError::InvalidTransition);
        }
        if let Some(old) = entry.settlement.as_option() {
            let mut bound = old.clone();
            if bound.sender_peer_id.is_none() {
                bound.sender_peer_id = Some(command.evidence.sender.to_string());
            }
            return if &bound == receipt {
                Err(MessageError::AlreadySettled(Box::new(old.clone())))
            } else {
                Err(MessageError::Conflict)
            };
        }
        Ok(Decision::event(PeerEvent {
            event: Some(
                trogonai_peers_proto::v1alpha1::PeerMessageSettled {
                    receipt: buffa::MessageField::some(receipt.clone()),
                }
                .into(),
            ),
        }))
    }
}
