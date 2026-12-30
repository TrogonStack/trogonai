use std::num::NonZeroU64;

use trogon_decider::{Decider, Decision, WritePrecondition};

use super::ChannelError;
use super::domain::{ChannelRecoveryId, ChannelStreamId};
use super::events::{ChannelArchived, ChannelRotated, MemberLeft, ReaderCursorAdvanced};
use super::recovery::{ChannelRecoveryAction, ChannelRecoveryEvent, ChannelRecoveryState};
use super::state::ChannelState;

/// Appends one recovery decision for a frozen legacy channel history.
///
/// The command carries the immutable base state at [`super::constants::CHANNEL_HISTORY_LIMIT`].
/// Prior recovery history lives on [`ChannelRecoveryState`]. The host validates successor
/// creation order, room, and revision before committing a rotate.
#[derive(Debug, Clone)]
pub struct RecoverChannel {
    recovery: ChannelRecoveryId,
    base: ChannelState,
    expected_revision: NonZeroU64,
    action: ChannelRecoveryAction,
}

impl RecoverChannel {
    pub fn new(
        channel: ChannelStreamId,
        base: ChannelState,
        expected_revision: NonZeroU64,
        action: ChannelRecoveryAction,
    ) -> Self {
        let recovery = ChannelRecoveryId::new(channel);
        Self {
            recovery,
            base,
            expected_revision,
            action,
        }
    }

    pub fn channel(&self) -> &ChannelStreamId {
        self.recovery.channel()
    }

    pub fn recovery_id(&self) -> &ChannelRecoveryId {
        &self.recovery
    }

    pub fn base(&self) -> &ChannelState {
        &self.base
    }

    pub fn expected_revision(&self) -> NonZeroU64 {
        self.expected_revision
    }

    pub fn action(&self) -> &ChannelRecoveryAction {
        &self.action
    }
}

impl Decider for RecoverChannel {
    type StreamId = ChannelRecoveryId;
    type State = ChannelRecoveryState;
    type Event = ChannelRecoveryEvent;
    type DecideError = ChannelError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.recovery
    }

    fn decide(state: &ChannelRecoveryState, command: &Self) -> Result<Decision<Self>, ChannelError> {
        let projected = command.base.clone().project_recovery(command.channel(), state)?;
        projected.admit_recovery(command.channel(), command.expected_revision, &command.action)?;
        let revision = command
            .expected_revision
            .get()
            .checked_add(1)
            .ok_or(ChannelError::InvalidRevision)?;
        let scope = command.channel().scope().clone();
        let event = match &command.action {
            ChannelRecoveryAction::Archive => ChannelRecoveryEvent::Archived(ChannelArchived { scope, revision }),
            ChannelRecoveryAction::Rotate(successor) => ChannelRecoveryEvent::Rotated(ChannelRotated {
                scope,
                revision,
                successor_channel_id: successor.scope().channel_id.clone(),
            }),
            ChannelRecoveryAction::Leave(principal) => ChannelRecoveryEvent::Left(MemberLeft {
                scope,
                revision,
                principal: principal.clone(),
            }),
            ChannelRecoveryAction::Advance(principal, cursor) => {
                ChannelRecoveryEvent::CursorAdvanced(ReaderCursorAdvanced {
                    scope,
                    revision,
                    principal: principal.clone(),
                    cursor: *cursor,
                })
            }
        };
        Ok(Decision::event(event))
    }
}
