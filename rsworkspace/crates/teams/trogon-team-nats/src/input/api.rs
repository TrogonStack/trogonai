use std::num::NonZeroU32;

use async_nats::jetstream;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandPrincipal, Decider, PrincipalKind, ReadFrom,
    ReadStreamRequest, ReplayLimit, StreamAppend, read_stream_for_execution,
};
use trogon_team::input::{
    AnswerSessionInput, INPUT_HISTORY_LIMIT, InputError, InputEvent, InputPhase, InputState, InputStreamId,
    RequestSessionInput, WithdrawSessionInput,
};
use trogon_team_service::TeamServiceError;

use super::config::InputStoreConfig;
use super::store::InputJetStreamStore;

/// Durable, tenant-scoped Session input histories for Team peer attachments.
#[derive(Clone)]
pub struct SessionInputs {
    store: InputJetStreamStore,
}

impl SessionInputs {
    /// Opens (or validates) the protected input history for `tenant`.
    pub async fn open(js: jetstream::Context, tenant: &str, capacity: NonZeroU32) -> Result<Self, TeamServiceError> {
        let config = InputStoreConfig::new(tenant, capacity)?;
        Ok(Self {
            store: InputJetStreamStore::open(js, &config).await?,
        })
    }

    /// Replays protected history for one input stream. Missing histories are empty.
    pub async fn read(&self, stream: &InputStreamId) -> Result<InputState, TeamServiceError> {
        self.require_tenant(stream)?;
        self.load(stream).await
    }

    /// Opens a review-choice request. Exact retries are idempotent.
    pub async fn request(
        &self,
        command: &RequestSessionInput,
        principal: &CommandPrincipal,
    ) -> Result<InputState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_worker(principal, command.stream_id().scope().agent_id.as_str())?;
        self.execute(command, principal, |phase| {
            matches!(phase,
                InputPhase::Pending { requested_at, expires_at }
                | InputPhase::Answered { requested_at, expires_at, .. }
                | InputPhase::Withdrawn { requested_at, expires_at, .. }
                if *requested_at == command.now() && *expires_at == command.expires_at()
            )
        })
        .await
    }

    /// Records an authorized Person choice or decline. Exact retries are idempotent.
    pub async fn answer(
        &self,
        command: &AnswerSessionInput,
        principal: &CommandPrincipal,
    ) -> Result<InputState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_person(principal, command.person_id().as_str())?;
        self.execute(command, principal, |phase| {
            matches!(phase, InputPhase::Answered { person_id, decision, .. }
                if person_id == command.person_id() && *decision == command.decision())
        })
        .await
    }

    /// Withdraws a pending request after attachment loss. Exact retries are idempotent.
    pub async fn withdraw(
        &self,
        command: &WithdrawSessionInput,
        principal: &CommandPrincipal,
    ) -> Result<InputState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_worker(principal, command.stream_id().scope().agent_id.as_str())?;
        self.execute(command, principal, |phase| {
            matches!(phase, InputPhase::Withdrawn { .. })
        })
        .await
    }

    async fn execute<C>(
        &self,
        command: &C,
        principal: &CommandPrincipal,
        committed: impl FnOnce(&InputPhase) -> bool + Send,
    ) -> Result<InputState, TeamServiceError>
    where
        C: Decider<StreamId = InputStreamId, State = InputState, Event = InputEvent, DecideError = InputError> + Sync,
    {
        let stream = command.stream_id().clone();
        // Validate subject history against the full InputStreamId before deciding.
        // Subject tokens are only project/team/request; scope equality is pinned here.
        self.load(&stream).await?;
        match CommandExecution::new(&self.store, command)
            .with_principal(principal.clone())
            .with_replay_limit(ReplayLimit::new(INPUT_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(result.state),
            Err(CommandError::Decide(InputError::Idempotent)) => self.load(&stream).await,
            Err(CommandError::Decide(error)) => Err(map_decide(error)),
            Err(CommandError::Append(source)) => {
                let state = self.load(&stream).await?;
                if committed(state.phase()) {
                    Ok(state)
                } else if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict {
                    Err(TeamServiceError::Conflict)
                } else {
                    Err(TeamServiceError::Unavailable)
                }
            }
            Err(CommandError::PreconditionConflict(_)) => Err(TeamServiceError::Conflict),
            Err(CommandError::ReplayLimitExceeded(_)) => Err(TeamServiceError::HistoryLimit),
            Err(CommandError::ReadStream(_)) | Err(CommandError::Overloaded(_)) => Err(TeamServiceError::Unavailable),
            Err(_) => Err(TeamServiceError::InvalidHistory),
        }
    }

    async fn load(&self, stream: &InputStreamId) -> Result<InputState, TeamServiceError> {
        let max = INPUT_HISTORY_LIMIT.get();
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(max + 1),
        )
        .await
        .map_err(|_| TeamServiceError::Unavailable)?;
        if read.events.len() as u64 > max {
            return Err(TeamServiceError::HistoryLimit);
        }
        let mut previous = None;
        let mut decoded_events = Vec::with_capacity(read.events.len());
        for event in read.events {
            if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(TeamServiceError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<InputEvent>()
                .map_err(|_| TeamServiceError::InvalidHistory)?
                .into_decoded()
                .ok_or(TeamServiceError::InvalidHistory)?;
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(TeamServiceError::InvalidHistory);
        }
        // Pin full scope equality; subject tokens alone are not authority.
        InputState::replay(stream, &decoded_events).map_err(map_replay)
    }

    fn require_tenant(&self, stream: &InputStreamId) -> Result<(), TeamServiceError> {
        if stream.scope().tenant_id != self.store.tenant() {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }
}

fn require_worker(principal: &CommandPrincipal, agent_id: &str) -> Result<(), TeamServiceError> {
    if principal.kind() != PrincipalKind::Agent || principal.id().as_str() != agent_id {
        return Err(TeamServiceError::Denied);
    }
    Ok(())
}

fn require_person(principal: &CommandPrincipal, person_id: &str) -> Result<(), TeamServiceError> {
    if principal.kind() != PrincipalKind::Person || principal.id().as_str() != person_id {
        return Err(TeamServiceError::Denied);
    }
    Ok(())
}

fn map_decide(error: InputError) -> TeamServiceError {
    match error {
        InputError::Idempotent => TeamServiceError::Conflict,
        InputError::StaleRevision | InputError::Conflict | InputError::AlreadyRequested => TeamServiceError::Conflict,
        InputError::MissingInput => TeamServiceError::NotFound,
        InputError::UnauthorizedPerson | InputError::WrongCaller | InputError::WrongAttachment => {
            TeamServiceError::Denied
        }
        InputError::WrongStream | InputError::MissingEvent | InputError::InvalidSnapshot => {
            TeamServiceError::InvalidHistory
        }
        InputError::HistoryLimit => TeamServiceError::HistoryLimit,
        InputError::InvalidScope
        | InputError::InvalidId
        | InputError::InvalidExpiry
        | InputError::InvalidRevision
        | InputError::Expired
        | InputError::AlreadyTerminal => TeamServiceError::InvalidInput,
    }
}

fn map_replay(error: InputError) -> TeamServiceError {
    match error {
        InputError::WrongStream
        | InputError::MissingEvent
        | InputError::InvalidSnapshot
        | InputError::InvalidRevision
        | InputError::AlreadyRequested
        | InputError::AlreadyTerminal
        | InputError::Expired
        | InputError::InvalidExpiry => TeamServiceError::InvalidHistory,
        InputError::HistoryLimit => TeamServiceError::HistoryLimit,
        other => map_decide(other),
    }
}
