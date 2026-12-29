use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::ChannelStreamId;
use super::events::{ChannelArchived, ChannelEvent};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Freezes the channel so further joins and posts are refused.
#[derive(Debug, Clone)]
pub struct ArchiveChannel {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
}

impl ArchiveChannel {
    pub fn new(channel: ChannelStreamId, expected_revision: NonZeroU64) -> Self {
        Self {
            channel,
            expected_revision,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }
}

impl Decider for ArchiveChannel {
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
        let revision = state.next_revision(&command.channel, command.expected_revision, HistoryAdmission::Archive)?;
        Ok(Decision::event(ChannelEvent::Archived(ChannelArchived {
            scope: command.channel.scope().clone(),
            revision,
        })))
    }
}
