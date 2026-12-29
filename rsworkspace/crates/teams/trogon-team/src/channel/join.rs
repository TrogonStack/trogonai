use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::{ChannelPrincipal, ChannelStreamId};
use super::events::{ChannelEvent, MemberJoined};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Adds a trusted host principal to the channel membership.
#[derive(Debug, Clone)]
pub struct JoinChannel {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
    principal: ChannelPrincipal,
}

impl JoinChannel {
    pub fn new(channel: ChannelStreamId, expected_revision: NonZeroU64, principal: ChannelPrincipal) -> Self {
        Self {
            channel,
            expected_revision,
            principal,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }

    pub fn principal(&self) -> &ChannelPrincipal {
        &self.principal
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }
}

impl Decider for JoinChannel {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        state.require_open(&command.channel)?;
        let revision = state.next_revision(&command.channel, command.expected_revision, HistoryAdmission::Join)?;
        state.require_absent_member(&command.principal)?;
        Ok(Decision::event(ChannelEvent::Joined(MemberJoined {
            scope: command.channel.scope().clone(),
            revision,
            principal: command.principal.clone(),
        })))
    }
}
