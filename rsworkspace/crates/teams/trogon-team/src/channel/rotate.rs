use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::ChannelStreamId;
use super::events::{ChannelEvent, ChannelRotated};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Archives the channel and records an immutable same-team successor link.
///
/// The host must separately confirm the successor stream is open, has room, and was
/// created later in the same NATS stream. Rotation does not copy posts, cursors, or
/// membership.
#[derive(Debug, Clone)]
pub struct RotateChannel {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
    successor: ChannelStreamId,
}

impl RotateChannel {
    pub fn new(channel: ChannelStreamId, expected_revision: NonZeroU64, successor: ChannelStreamId) -> Self {
        Self {
            channel,
            expected_revision,
            successor,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }

    pub fn successor(&self) -> &ChannelStreamId {
        &self.successor
    }

    /// Check the source without reserving its archive slot. Commit repeats
    /// this check against the state loaded for the conditional append.
    pub fn admit(&self, state: &ChannelState) -> Result<u64, ChannelError> {
        let scope = state.require_open(&self.channel)?;
        ChannelState::require_compatible_successor(scope, &self.successor)?;
        state.next_revision(&self.channel, self.expected_revision, HistoryAdmission::Archive)
    }
}

impl Decider for RotateChannel {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        let revision = command.admit(state)?;
        Ok(Decision::event(ChannelEvent::Rotated(ChannelRotated {
            scope: command.channel.scope().clone(),
            revision,
            successor_channel_id: command.successor.scope().channel_id.clone(),
        })))
    }
}
