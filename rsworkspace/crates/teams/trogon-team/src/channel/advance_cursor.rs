use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::domain::{ChannelPrincipal, ChannelStreamId};
use super::events::{ChannelEvent, ReaderCursorAdvanced};
use super::state::HistoryAdmission;
use super::{ChannelError, ChannelState};

/// Persists a reader's durable catch-up position within their visible window.
#[derive(Debug, Clone)]
pub struct AdvanceReaderCursor {
    channel: ChannelStreamId,
    expected_revision: NonZeroU64,
    principal: ChannelPrincipal,
    cursor: u64,
}

impl AdvanceReaderCursor {
    pub fn new(
        channel: ChannelStreamId,
        expected_revision: NonZeroU64,
        principal: ChannelPrincipal,
        cursor: u64,
    ) -> Self {
        Self {
            channel,
            expected_revision,
            principal,
            cursor,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        &self.channel
    }

    pub fn principal(&self) -> &ChannelPrincipal {
        &self.principal
    }

    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }
}

impl Decider for AdvanceReaderCursor {
    type StreamId = ChannelStreamId;
    type State = ChannelState;
    type Event = ChannelEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.channel
    }

    fn decide(state: &ChannelState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        // Cursor updates remain allowed after archive so members can finish catch-up.
        let scope = state.snapshot().scope.as_ref().ok_or(ChannelError::MissingChannel)?;
        if scope != command.channel.scope() {
            return Err(ChannelError::WrongStream);
        }
        let revision = state.next_revision(
            &command.channel,
            command.expected_revision,
            HistoryAdmission::Cursor {
                principal: &command.principal,
                cursor: command.cursor,
            },
        )?;
        state.validate_cursor(&command.principal, command.cursor)?;
        Ok(Decision::event(ChannelEvent::CursorAdvanced(ReaderCursorAdvanced {
            scope: command.channel.scope().clone(),
            revision,
            principal: command.principal.clone(),
            cursor: command.cursor,
        })))
    }
}
