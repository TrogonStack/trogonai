use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::{ChannelPrincipal, ChannelStreamId};
use super::events::{ChannelEvent, MemberLeft};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Revokes a principal's channel membership and durable cursor.
#[derive(Debug, Clone)]
pub struct LeaveChannel {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
    principal: ChannelPrincipal,
}

impl LeaveChannel {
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

impl Decider for LeaveChannel {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        // Leave remains possible after archive so a host can clear residual membership.
        let scope = state.snapshot().scope.as_ref().ok_or(ChannelError::MissingChannel)?;
        if scope != command.channel.scope() {
            return Err(ChannelError::WrongStream);
        }
        let revision = state.next_revision(&command.channel, command.expected_revision, HistoryAdmission::Leave)?;
        state.require_member(&command.principal)?;
        Ok(Decision::event(ChannelEvent::Left(MemberLeft {
            scope: command.channel.scope().clone(),
            revision,
            principal: command.principal.clone(),
        })))
    }
}
