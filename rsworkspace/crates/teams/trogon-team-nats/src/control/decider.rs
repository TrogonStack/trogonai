use std::time::{SystemTime, UNIX_EPOCH};

use trogon_decider_runtime::{Decider, Decision, WritePrecondition};

use super::ControlError;
use super::action::{next_status, require_action};
use super::aggregate::ControlAggregate;
use super::event::ControlEvent;
use super::stream_id::ControlStreamId;
use super::types::ControlCommand;

/// Applies one already-authorized operator control command to a handoff stream.
pub(crate) struct DecideControl {
    stream: ControlStreamId,
    command: ControlCommand,
    at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DecideControlError {
    #[error(transparent)]
    Control(#[from] ControlError),
    /// The durable decision for this request id is already present.
    #[error("handoff control command already applied")]
    AlreadyApplied,
}

impl DecideControl {
    pub(crate) fn new(stream: ControlStreamId, command: ControlCommand) -> Result<Self, ControlError> {
        command.validate()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ControlError::Unavailable)?;
        let at_unix_ms = u64::try_from(now.as_millis()).map_err(|_| ControlError::Unavailable)?;
        Ok(Self {
            stream,
            command,
            at_unix_ms,
        })
    }
}

impl ControlCommand {
    pub(super) fn validate(&self) -> Result<(), ControlError> {
        if self.expected_revision == 0
            || self.actor.trim().is_empty()
            || self.actor.len() > 1024
            || self.reason.trim().is_empty()
            || self.reason.len() > 4096
            || self.request_id.trim().is_empty()
            || self.request_id.len() > 256
        {
            return Err(ControlError::Invalid);
        }
        require_action(&self.action)?;
        Ok(())
    }
}

impl Decider for DecideControl {
    type StreamId = ControlStreamId;
    type State = ControlAggregate;
    type Event = ControlEvent;
    type DecideError = DecideControlError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &ControlAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.decisions.contains_key(&command.command.request_id) {
            already_applied(state, &command.command)?;
            return Err(DecideControlError::AlreadyApplied);
        }
        if state.revision != command.command.expected_revision {
            return Err(ControlError::Conflict.into());
        }
        let action = require_action(&command.command.action)?;
        let status = next_status(&state.status, action)?;
        let revision = state.revision.checked_add(1).ok_or(ControlError::Invalid)?;
        Ok(Decision::event(ControlEvent {
            revision,
            status: status.into(),
            action: action.into(),
            actor: command.command.actor.clone(),
            reason: command.command.reason.clone(),
            request_id: command.command.request_id.clone(),
            at_unix_ms: command.at_unix_ms,
        }))
    }
}

/// Confirms the durable history already records this idempotent request.
pub(crate) fn already_applied(state: &ControlAggregate, command: &ControlCommand) -> Result<(), ControlError> {
    if state.decisions.get(&command.request_id) == Some(command) {
        Ok(())
    } else {
        Err(ControlError::Conflict)
    }
}
