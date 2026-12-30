use super::accepted_message::AcceptedMessage;
use super::domain::*;
use super::state::PeerState;
use super::{EvolveError, MessageError, state};
use chrono::{DateTime, Utc};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::peers::v1alpha1::PeerEvent;
#[derive(Debug, Clone)]
pub struct IntakeMessage {
    pub(crate) evidence: AcceptedMessage,
    pub(crate) now: DateTime<Utc>,
}
impl IntakeMessage {
    pub fn evidence(&self) -> &AcceptedMessage {
        &self.evidence
    }
    pub fn new(evidence: AcceptedMessage, now: DateTime<Utc>) -> Self {
        Self { evidence, now }
    }
}
impl Decider for IntakeMessage {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = MessageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    fn stream_id(&self) -> &PeerId {
        &self.evidence.recipient
    }
    fn decide(state: Active<'_, PeerState>, command: &Self) -> Result<Decision<Self>, MessageError> {
        let state = state.into_state();
        super::intake_guard::recipient_evidence(state, &command.evidence, command.now)?;
        super::intake_guard::prior_intake(state, &command.evidence)?;
        let expires = state::read_time(command.evidence.message.expires_at.as_option(), "expires_at")?;
        if command.now >= expires {
            return Err(MessageError::RequiresDisposition);
        }
        let (count, bytes) = super::message_rules::pending_inbox(state)?;
        if count >= 64 || bytes + u64::from(command.evidence.message.content_size_bytes.unwrap_or(0)) > 131072 {
            return Err(MessageError::DeferIntake);
        }
        let ordinal = state
            .next_intake_ordinal
            .filter(|n| *n > 0 && *n < u64::MAX)
            .ok_or(EvolveError::InvalidMessageTransition)?;
        Ok(Decision::event(PeerEvent {
            event: Some(
                trogonai_proto::peers::v1alpha1::PeerMessageIntakeRecorded {
                    entry: buffa::MessageField::some(trogonai_proto::peers::v1alpha1::InboxEntry {
                        message: buffa::MessageField::some(command.evidence.message.clone()),
                        intake_ordinal: Some(ordinal),
                        ..Default::default()
                    }),
                }
                .into(),
            ),
        }))
    }
}
