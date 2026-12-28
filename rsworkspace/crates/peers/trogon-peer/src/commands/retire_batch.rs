use super::domain::PeerId;
use super::state::PeerState;
use super::{MessageError, retire_rules};
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::peers::v1alpha1::{PeerBatchRetired, PeerEvent};

#[derive(Debug, Clone)]
pub struct RetireBatch {
    peer: PeerId,
    retirement: PeerBatchRetired,
}

impl RetireBatch {
    pub fn peer(&self) -> &PeerId {
        &self.peer
    }

    pub fn retirement(&self) -> &PeerBatchRetired {
        &self.retirement
    }

    pub fn new(peer: PeerId, retirement: PeerBatchRetired) -> Self {
        Self { peer, retirement }
    }
}

impl Decider for RetireBatch {
    type StreamId = PeerId;
    type State = PeerState;
    type Event = PeerEvent;
    type DecideError = MessageError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &PeerId {
        &self.peer
    }

    fn decide(state: &PeerState, command: &Self) -> Result<Decision<Self>, MessageError> {
        retire_rules::retirement(state, &command.peer, &command.retirement)?;
        Ok(Decision::event(PeerEvent {
            event: Some(command.retirement.clone().into()),
        }))
    }
}
