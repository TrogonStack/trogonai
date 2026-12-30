use std::num::NonZeroU64;

use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::teams::{MemberRemoved, TeamEvent};

use super::{MemberId, TeamError, TeamState, TeamStreamId};

/// Removes an Agent at a specific team revision.
#[derive(Debug, Clone)]
pub struct RemoveMember {
    team: TeamStreamId,
    expected_revision: NonZeroU64,
    member: MemberId,
}

impl RemoveMember {
    /// The expected revision belongs to the team, independent of Agent revisions.
    pub fn new(team: TeamStreamId, expected_revision: NonZeroU64, member: MemberId) -> Self {
        Self {
            team,
            expected_revision,
            member,
        }
    }

    /// Identifies the Agent for command authorization before the stream is read.
    pub fn member(&self) -> &MemberId {
        &self.member
    }
}

impl Decider for RemoveMember {
    type StreamId = TeamStreamId;
    type State = TeamState;
    type Event = TeamEvent;
    type DecideError = TeamError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.team
    }

    fn decide(state: Active<'_, TeamState>, command: &Self) -> Result<Decision<Self>, TeamError> {
        let revision = state.next_revision(&command.team, command.expected_revision)?;
        let agent = command.member.as_ref();
        state.remove_index(agent)?;
        Ok(Decision::event(TeamEvent {
            event: MemberRemoved {
                scope: MessageField::some(command.team.scope().clone()),
                revision: Some(revision),
                agent_id: MessageField::some(agent.clone()),
            }
            .into(),
        }))
    }
}
