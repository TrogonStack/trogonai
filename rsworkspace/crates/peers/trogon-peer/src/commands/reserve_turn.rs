use super::MessageError;
use super::domain::*;
use super::state::PeerState;
use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::peers::v1alpha1::{PeerEvent, PeerTurnReserved};

#[derive(Debug, Clone)]
pub struct ReserveTurn {
    owner: TrustedPeerOwner,
    attachment: AttachmentRef,
    message_id: MessageId,
    now: DateTime<Utc>,
    expected_attempt: Option<u32>,
}

impl ReserveTurn {
    pub fn owner(&self) -> &TrustedPeerOwner {
        &self.owner
    }

    pub fn attachment(&self) -> &AttachmentRef {
        &self.attachment
    }

    pub fn message_id(&self) -> &MessageId {
        &self.message_id
    }

    pub fn new(owner: TrustedPeerOwner, attachment: AttachmentRef, message_id: MessageId, now: DateTime<Utc>) -> Self {
        Self {
            owner,
            attachment,
            message_id,
            now,
            expected_attempt: None,
        }
    }

    /// Restrict reservation to one decided next attempt. A mismatch fails closed.
    pub fn for_attempt(mut self, attempt: u32) -> Self {
        self.expected_attempt = Some(attempt);
        self
    }
}

impl Decider for ReserveTurn {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = MessageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &PeerId {
        self.attachment.peer_id()
    }

    fn decide(state: &PeerState, command: &Self) -> Result<Decision<Self>, MessageError> {
        let live = super::heartbeat::guard_live_attachment(state, &command.owner, &command.attachment, command.now)?;
        let (batch, attempt) = super::turn_rules::reservation(state, command.message_id.as_str(), command.now)?;
        if command.expected_attempt.is_some_and(|expected| expected != attempt) {
            return Err(MessageError::InvalidTransition);
        }
        if command.now.timestamp_subsec_nanos() >= 1_000_000_000 {
            return Err(super::EvolveError::TimestampRange { field: "reserved_at" }.into());
        }
        Ok(Decision::event(PeerEvent {
            event: Some(
                PeerTurnReserved {
                    attachment_ref: live.attachment_ref.clone(),
                    batch_id: batch.batch_id.clone(),
                    message_id: Some(command.message_id.as_str().to_owned()),
                    attempt: Some(attempt),
                    reserved_at: MessageField::some(trogonai_proto::convert::timestamp_from_datetime(&command.now)),
                }
                .into(),
            ),
        }))
    }
}
