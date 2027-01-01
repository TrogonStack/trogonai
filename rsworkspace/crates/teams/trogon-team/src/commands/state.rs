use std::num::NonZeroU64;

use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_teams_proto::{AgentId, Event, TeamEvent, TeamScope, TeamStateSnapshot};

use super::{TeamError, TeamStreamId};

/// Replay of a single team's ordered history. The default represents no history.
#[derive(Clone, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct TeamState(TeamStateSnapshot);

impl StateSnapshot for TeamState {
    type Payload = TeamStateSnapshot;
}

/// The payload cannot be produced by the team's membership transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TeamSnapshotError {
    #[error("invalid or missing team scope")]
    Scope,
    #[error("team revision is missing or inconsistent with the member count")]
    Revision,
    #[error("team member identifiers must be nonempty, sorted and unique")]
    Members,
}

impl TryFrom<TeamStateSnapshot> for TeamState {
    type Error = TeamSnapshotError;

    fn try_from(value: TeamStateSnapshot) -> Result<Self, Self::Error> {
        if value == TeamStateSnapshot::default() {
            return Ok(Self(value));
        }
        let scope = value.scope.as_option().ok_or(TeamSnapshotError::Scope)?;
        TeamStreamId::parts(scope).map_err(|_| TeamSnapshotError::Scope)?;
        let revision = value.revision.ok_or(TeamSnapshotError::Revision)?;
        let ids = &value.member_ids;
        let count = ids.len() as u64;
        // Each change after creation adds or removes exactly one member.
        if count >= revision || (revision - count).is_multiple_of(2) {
            return Err(TeamSnapshotError::Revision);
        }
        if ids.iter().any(|id| id.value.is_empty()) || !ids.is_sorted_by(|a, b| a.value < b.value) {
            return Err(TeamSnapshotError::Members);
        }
        Ok(Self(value))
    }
}

impl AsRef<TeamStateSnapshot> for TeamState {
    fn as_ref(&self) -> &TeamStateSnapshot {
        &self.0
    }
}

impl TeamState {
    /// Verifies the external stream binding even for a history containing only creation.
    pub fn replay(stream: &TeamStreamId, events: &[TeamEvent]) -> Result<Self, TeamError> {
        let state = events.iter().try_fold(Self::default(), Self::evolve)?;
        if !events.is_empty() && state.0.scope.as_option() != Some(stream.scope()) {
            return Err(TeamError::WrongStream);
        }
        Ok(state)
    }

    pub(super) fn require_missing(&self) -> Result<(), TeamError> {
        if self.0 == TeamStateSnapshot::default() {
            Ok(())
        } else {
            Err(TeamError::AlreadyCreated)
        }
    }

    fn revision(&self, scope: &TeamScope) -> Result<u64, TeamError> {
        if self.0.scope.as_option().ok_or(TeamError::MissingTeam)? != scope {
            return Err(TeamError::WrongStream);
        }
        self.0.revision.ok_or(TeamError::MissingTeam)
    }

    pub(super) fn next_revision(&self, stream: &TeamStreamId, expected: NonZeroU64) -> Result<u64, TeamError> {
        if self.revision(stream.scope())? != expected.get() {
            return Err(TeamError::StaleRevision);
        }
        expected.get().checked_add(1).ok_or(TeamError::InvalidRevision)
    }

    fn require_next(&self, scope: &TeamScope, revision: Option<u64>) -> Result<(), TeamError> {
        let next = self.revision(scope)?.checked_add(1).ok_or(TeamError::InvalidRevision)?;
        if revision != Some(next) {
            return Err(TeamError::InvalidRevision);
        }
        Ok(())
    }

    pub(super) fn add_index(&self, id: &AgentId) -> Result<usize, TeamError> {
        if id.value.is_empty() {
            return Err(TeamError::InvalidMember);
        }
        match self.0.member_ids.binary_search_by(|m| m.value.cmp(&id.value)) {
            Ok(_) => Err(TeamError::AlreadyMember),
            Err(index) => Ok(index),
        }
    }

    pub(super) fn remove_index(&self, id: &AgentId) -> Result<usize, TeamError> {
        if id.value.is_empty() {
            return Err(TeamError::InvalidMember);
        }
        self.0
            .member_ids
            .binary_search_by(|m| m.value.cmp(&id.value))
            .map_err(|_| TeamError::NotMember)
    }
}

impl Terminal for TeamState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl Evolve<TeamEvent> for TeamState {
    type Error = TeamError;

    fn evolve(self, event: &TeamEvent) -> Result<Self, TeamError> {
        let mut state = self;
        state.0.revision = match event.event.as_ref().ok_or(TeamError::MissingEvent)? {
            Event::TeamCreated(created) => {
                state.require_missing()?;
                TeamStreamId::parts(&created.scope)?;
                if created.revision != Some(1) {
                    return Err(TeamError::InvalidRevision);
                }
                state.0.scope = created.scope.clone();
                created.revision
            }
            Event::MemberAdded(added) => {
                state.require_next(&added.scope, added.revision)?;
                let index = state.add_index(&added.agent_id)?;
                state.0.member_ids.insert(index, (*added.agent_id).clone());
                added.revision
            }
            Event::MemberRemoved(removed) => {
                state.require_next(&removed.scope, removed.revision)?;
                let index = state.remove_index(&removed.agent_id)?;
                state.0.member_ids.remove(index);
                removed.revision
            }
        };
        Ok(state)
    }
}
