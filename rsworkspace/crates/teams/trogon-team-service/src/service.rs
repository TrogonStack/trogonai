use std::num::NonZeroU64;

use buffa::{Inline, MessageField};
use trogon_decider_runtime::{
    AppendFailure, AuthorizationDeniedError, CommandAuthorizer, CommandError, CommandExecution, CommandPrincipal,
    Decider, Evolve, ReadFrom, ReadStreamRequest, ReplayLimit, read_stream_for_execution,
};
use trogon_team::{AddMember, CreateTeam, MemberId, RemoveMember, TeamError, TeamState, TeamStreamId};
use trogonai_proto::teams::{
    AddMemberRequest, AddMemberResponse, AgentId, AgentLifecycle, CreateTeamRequest, CreateTeamResponse,
    GetTeamRequest, GetTeamResponse, ProjectId, RemoveMemberRequest, RemoveMemberResponse, Team, TeamEvent, TeamId,
    TeamScope,
};

use crate::constants::HISTORY_LIMIT;
use crate::{AgentDirectory, ScopedTeamStore, TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error};

pub struct TeamService<S, P, D> {
    store: S,
    policy: P,
    directory: D,
}

impl<S: ScopedTeamStore, P: TeamPolicy, D: AgentDirectory> TeamService<S, P, D> {
    pub fn new(store: S, policy: P, directory: D) -> Self {
        Self {
            store,
            policy,
            directory,
        }
    }

    fn stream(
        &self,
        caller: &TeamCaller,
        project_id: MessageField<ProjectId, Inline<ProjectId>>,
        team_id: MessageField<TeamId, Inline<TeamId>>,
    ) -> Result<TeamStreamId, Error> {
        if self.store.tenant() != caller.tenant() {
            return Err(Error::Denied);
        }
        TeamStreamId::try_from(TeamScope {
            tenant_id: MessageField::some(caller.tenant().clone()),
            project_id,
            team_id,
        })
        .map_err(|_| Error::InvalidInput)
    }

    pub async fn create_team(
        &self,
        caller: &TeamCaller,
        request: CreateTeamRequest,
    ) -> Result<CreateTeamResponse, Error> {
        let command = CreateTeam::new(self.stream(caller, request.project_id, request.team_id)?);
        Ok(CreateTeamResponse {
            team: MessageField::some(self.execute(caller, &command).await?),
        })
    }

    pub async fn add_member(&self, caller: &TeamCaller, request: AddMemberRequest) -> Result<AddMemberResponse, Error> {
        let command = AddMember::new(
            self.stream(caller, request.project_id, request.team_id)?,
            revision(request.expected_revision)?,
            member(request.agent_id)?,
        );
        Ok(AddMemberResponse {
            team: MessageField::some(self.execute(caller, &command).await?),
        })
    }

    pub async fn remove_member(
        &self,
        caller: &TeamCaller,
        request: RemoveMemberRequest,
    ) -> Result<RemoveMemberResponse, Error> {
        let command = RemoveMember::new(
            self.stream(caller, request.project_id, request.team_id)?,
            revision(request.expected_revision)?,
            member(request.agent_id)?,
        );
        Ok(RemoveMemberResponse {
            team: MessageField::some(self.execute(caller, &command).await?),
        })
    }

    async fn execute<C: MembershipCommand>(&self, caller: &TeamCaller, command: &C) -> Result<Team, Error> {
        let stream = command.stream_id();
        let operation = command.operation();
        self.policy
            .authorize(caller.principal(), stream.scope(), operation)
            .await?;
        // Removing a member must still work when its registry record is archived or absent.
        if let TeamOperation::Add(agent) = operation {
            let lifecycle = self
                .directory
                .lifecycle(caller.tenant(), &stream.scope().project_id, agent)
                .await?;
            if lifecycle != AgentLifecycle::Active {
                return Err(Error::AgentUnavailable);
            }
        }

        let permit = Permit {
            principal: caller.principal(),
            stream,
            operation,
        };
        let result = CommandExecution::new(&self.store, command)
            .with_principal(caller.principal().clone())
            .with_authorizer(permit)
            .with_replay_limit(ReplayLimit::new(HISTORY_LIMIT))
            .execute()
            .await
            .map_err(|error| match error {
                CommandError::Unauthorized(_) => Error::Denied,
                CommandError::Decide(error) => Error::Membership(error),
                CommandError::Append(source)
                    if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
                {
                    // NoStream skips replay, so an existing Team is detected at append.
                    match operation {
                        TeamOperation::Create => Error::Membership(TeamError::AlreadyCreated),
                        _ => Error::Conflict,
                    }
                }
                CommandError::ReadStream(_) | CommandError::Append(_) | CommandError::Overloaded(_) => {
                    Error::Unavailable
                }
                CommandError::ReplayLimitExceeded(_) => Error::HistoryLimit,
                _ => Error::InvalidHistory,
            })?;
        team(result.state, stream)
    }

    pub async fn get_team(&self, caller: &TeamCaller, request: GetTeamRequest) -> Result<GetTeamResponse, Error> {
        let stream = self.stream(caller, request.project_id, request.team_id)?;
        self.policy
            .authorize(caller.principal(), stream.scope(), TeamOperation::Get)
            .await?;
        // A command can append one more event after replaying the maximum allowed history.
        let max = HISTORY_LIMIT.get() + 1;
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: &stream,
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
            state = state.evolve(&decoded).map_err(|_| Error::InvalidHistory)?;
        }
        if previous != read.current_position {
            return Err(Error::InvalidHistory);
        }
        if previous.is_none() {
            return Err(Error::NotFound);
        }
        Ok(GetTeamResponse {
            team: MessageField::some(team(state, &stream)?),
        })
    }
}

fn revision(value: Option<u64>) -> Result<NonZeroU64, Error> {
    value.and_then(NonZeroU64::new).ok_or(Error::InvalidInput)
}

fn member(value: MessageField<AgentId, Inline<AgentId>>) -> Result<MemberId, Error> {
    MemberId::try_from(value.into_option().ok_or(Error::InvalidInput)?).map_err(|_| Error::InvalidInput)
}

fn team(state: TeamState, stream: &TeamStreamId) -> Result<Team, Error> {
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

trait MembershipCommand:
    Decider<StreamId = TeamStreamId, State = TeamState, Event = TeamEvent, DecideError = TeamError> + Sync
{
    fn operation(&self) -> TeamOperation<'_>;
}

impl MembershipCommand for CreateTeam {
    fn operation(&self) -> TeamOperation<'_> {
        TeamOperation::Create
    }
}

impl MembershipCommand for AddMember {
    fn operation(&self) -> TeamOperation<'_> {
        TeamOperation::Add(self.member().as_ref())
    }
}

impl MembershipCommand for RemoveMember {
    fn operation(&self) -> TeamOperation<'_> {
        TeamOperation::Remove(self.member().as_ref())
    }
}

/// Bind the asynchronous policy and registry checks to the exact runtime command.
struct Permit<'a> {
    principal: &'a CommandPrincipal,
    stream: &'a TeamStreamId,
    operation: TeamOperation<'a>,
}

impl<C: MembershipCommand> CommandAuthorizer<C> for Permit<'_> {
    fn authorize(&self, principal: &CommandPrincipal, command: &C) -> Result<(), AuthorizationDeniedError> {
        if principal != self.principal || command.stream_id() != self.stream || command.operation() != self.operation {
            return Err(AuthorizationDeniedError::new("team authorization mismatch"));
        }
        Ok(())
    }
}
