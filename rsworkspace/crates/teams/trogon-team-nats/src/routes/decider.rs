use std::time::{SystemTime, UNIX_EPOCH};

use trogon_decider_runtime::{Decider, Decision, WritePrecondition};

use super::RouteError;
use super::aggregate::RouteAggregate;
use super::event::RouteEvent;
use super::stream_id::RouteStreamId;
use super::types::RouteCommand;

/// Applies one already-authorized Team route command to a Team stream.
pub(crate) struct DecideRoute {
    stream: RouteStreamId,
    command: RouteCommand,
    at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DecideRouteError {
    #[error(transparent)]
    Route(#[from] RouteError),
    /// The durable decision for this request id is already present.
    #[error("team route command already applied")]
    AlreadyApplied,
}

impl DecideRoute {
    pub(crate) fn new(stream: RouteStreamId, command: RouteCommand) -> Result<Self, RouteError> {
        command.validate()?;
        if command.project != stream.project || command.team != stream.team {
            return Err(RouteError::InvalidInput);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| RouteError::Unavailable)?;
        let at_unix_ms = u64::try_from(now.as_millis()).map_err(|_| RouteError::Unavailable)?;
        Ok(Self {
            stream,
            command,
            at_unix_ms,
        })
    }
}

impl Decider for DecideRoute {
    type StreamId = RouteStreamId;
    type State = RouteAggregate;
    type Event = RouteEvent;
    type DecideError = DecideRouteError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream
    }

    fn decide(state: &RouteAggregate, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let (Some(project), Some(team)) = (&state.project, &state.team)
            && (project != &command.command.project || team != &command.command.team)
        {
            return Err(RouteError::InvalidHistory.into());
        }
        if state.decisions.contains_key(&command.command.request_id) {
            already_applied(state, &command.command)?;
            return Err(DecideRouteError::AlreadyApplied);
        }
        if state.revision != command.command.expected_revision {
            return Err(RouteError::Conflict.into());
        }
        let revision = state.revision.checked_add(1).ok_or(RouteError::InvalidInput)?;
        Ok(Decision::event(RouteEvent {
            revision,
            project: command.command.project.clone(),
            team: command.command.team.clone(),
            supervisor: command.command.supervisor.clone(),
            actor: command.command.actor.clone(),
            request_id: command.command.request_id.clone(),
            at_unix_ms: command.at_unix_ms,
        }))
    }
}

/// Confirms the durable history already records this idempotent request.
pub(crate) fn already_applied(state: &RouteAggregate, command: &RouteCommand) -> Result<(), RouteError> {
    if state.decisions.get(&command.request_id) == Some(command) {
        Ok(())
    } else {
        Err(RouteError::Conflict)
    }
}
