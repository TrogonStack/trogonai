use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::ChannelStreamId;
use super::events::{ChannelCreated, ChannelEvent};
use super::{ChannelError, ChannelState};

/// Establishes an empty channel at revision one.
#[derive(Debug, Clone)]
pub struct CreateChannel {
    channel: ChannelStreamId,
}

impl CreateChannel {
    pub fn new(channel: ChannelStreamId) -> Self {
        Self { channel }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }
}

impl Decider for CreateChannel {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        state.require_missing()?;
        Ok(Decision::event(ChannelEvent::Created(ChannelCreated {
            scope: command.channel.scope().clone(),
            revision: 1,
        })))
    }
}
