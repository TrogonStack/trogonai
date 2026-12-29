use std::num::NonZeroU64;

use trogon_decider::{Evolve, StateSnapshot};
use trogonai_proto::teams::{AgentId, Event, TeamEvent, TeamScope, TeamStateSnapshot};

use super::{TeamError, TeamStreamId};

/// Replay of a single team's ordered history. The default represents no history.
#[derive(Clone, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct TeamState(TeamStateSnapshot);

impl StateSnapshot for TeamState {
    type Payload = TeamStateSnapshot;
}

impl From<TeamStateSnapshot> for TeamState {
    fn from(value: TeamStateSnapshot) -> Self {
        Self(value)
    }
}

impl AsRef<TeamStateSnapshot> for TeamState {
    fn as_ref(&self) -> &TeamStateSnapshot {
        &self.0
    }
}

impl TeamState {
    /// Creation plus at most 16,384 additions. Later revisions can only remove members.
    pub const LAST_ADDITION_REVISION: u64 = 16_385;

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
        TeamStreamId::parts(scope)?;
        let revision = self.0.revision.ok_or(TeamError::InvalidSnapshot)?;
        let ids = &self.0.member_ids;
        let count = ids.len() as u64;
        // Each change after creation adds or removes exactly one member.
        if count >= revision
            || (revision - count).is_multiple_of(2)
            || ids.iter().any(|id| id.value.is_empty())
            || !ids.is_sorted_by(|a, b| a.value < b.value)
        {
            return Err(TeamError::InvalidSnapshot);
        }
        Ok(revision)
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
        // Both the Decider and replay must reject additions in the removal reserve.
        if self
            .0
            .revision
            .is_some_and(|revision| revision >= Self::LAST_ADDITION_REVISION)
        {
            return Err(TeamError::HistoryLimit);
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

impl Evolve<TeamEvent> for TeamState {
    type Error = TeamError;

    fn evolve(mut self, event: &TeamEvent) -> Result<Self, TeamError> {
        self.0.revision = match event.event.as_ref().ok_or(TeamError::MissingEvent)? {
            Event::TeamCreated(created) => {
                self.require_missing()?;
                TeamStreamId::parts(&created.scope)?;
                if created.revision != Some(1) {
                    return Err(TeamError::InvalidRevision);
                }
                self.0.scope = created.scope.clone();
                created.revision
            }
            Event::MemberAdded(added) => {
                self.require_next(&added.scope, added.revision)?;
                let index = self.add_index(&added.agent_id)?;
                self.0.member_ids.insert(index, (*added.agent_id).clone());
                added.revision
            }
            Event::MemberRemoved(removed) => {
                self.require_next(&removed.scope, removed.revision)?;
                let index = self.remove_index(&removed.agent_id)?;
                self.0.member_ids.remove(index);
                removed.revision
            }
        };
        Ok(self)
    }
}
