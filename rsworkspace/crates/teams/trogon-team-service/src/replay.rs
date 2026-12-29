use trogon_decider_runtime::{Evolve, ReadFrom, ReadStreamRequest, read_stream_for_execution};
use trogon_team::{TeamError, TeamState, TeamStreamId};
use trogonai_proto::teams::{Team, TeamEvent};

use crate::constants::REMOVE_REPLAY_LIMIT;
use crate::{ScopedTeamStore, TeamServiceError as Error};

/// Replay protected membership events for one Team stream.
///
/// Snapshots never authorize. Callers that need person-role checks must
/// authorize separately before invoking this.
pub async fn replay_team<S: ScopedTeamStore>(store: &S, stream: &TeamStreamId) -> Result<Team, Error> {
    if stream.scope().tenant_id.as_option() != Some(store.tenant()) {
        return Err(Error::Denied);
    }
    // A command can append one more event after replaying the maximum allowed history.
    let max = REMOVE_REPLAY_LIMIT.get() + 1;
    let read = read_stream_for_execution(
        store,
        ReadStreamRequest {
            stream_id: stream,
            from: ReadFrom::Beginning,
        },
        Some(max + 1),
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    if read.events.len() as u64 > max {
        return Err(Error::HistoryLimit);
    }
    let mut state = TeamState::default();
    let mut previous = None;
    for event in read.events {
        if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
            return Err(Error::InvalidHistory);
        }
        previous = Some(event.stream_position);
        let decoded = event
            .decode::<TeamEvent>()
            .map_err(|_| Error::InvalidHistory)?
            .into_decoded()
            .ok_or(Error::InvalidHistory)?;
        state = state.evolve(&decoded).map_err(|error| match error {
            TeamError::HistoryLimit => Error::HistoryLimit,
            _ => Error::InvalidHistory,
        })?;
    }
    if previous != read.current_position {
        return Err(Error::InvalidHistory);
    }
    if previous.is_none() {
        return Err(Error::NotFound);
    }
    team(state, stream)
}

pub(crate) fn team(state: TeamState, stream: &TeamStreamId) -> Result<Team, Error> {
    let snapshot = state.as_ref();
    if snapshot.scope.as_option() != Some(stream.scope()) {
        return Err(Error::InvalidHistory);
    }
    Ok(Team {
        scope: snapshot.scope.clone(),
        revision: snapshot.revision,
        member_ids: snapshot.member_ids.clone(),
    })
}
