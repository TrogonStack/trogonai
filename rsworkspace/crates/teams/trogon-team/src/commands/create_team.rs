use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::teams::{TeamCreated, TeamEvent};

use super::{TeamError, TeamState, TeamStreamId};

/// Establishes an empty team at revision one.
#[derive(Debug, Clone)]
pub struct CreateTeam {
    team: TeamStreamId,
}

impl CreateTeam {
    /// Targets the scoped team stream.
    pub fn new(team: TeamStreamId) -> Self {
        Self { team }
    }
}

impl Decider for CreateTeam {
    type StreamId = TeamStreamId;
    type State = TeamState;
    type Event = TeamEvent;
    type DecideError = TeamError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.team
    }

    fn decide(state: Active<'_, TeamState>, command: &Self) -> Result<Decision<Self>, TeamError> {
        state.require_missing()?;
        Ok(Decision::event(TeamEvent {
            event: TeamCreated {
                scope: MessageField::some(command.team.scope().clone()),
                revision: Some(1),
            }
            .into(),
        }))
    }
}
