use std::num::NonZeroU32;

use async_nats::jetstream;
use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, CommandPrincipal, Decider, PrincipalKind, ReadFrom,
    ReadStreamRequest, ReplayLimit, StreamAppend, StreamEvent, StreamPosition, read_stream_for_execution,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_team::tool_permission::{
    ConsumeToolPermission, DecideToolPermission, RequestToolPermission, TOOL_PERMISSION_HISTORY_LIMIT,
    ToolPermissionDecision, ToolPermissionError, ToolPermissionEvent, ToolPermissionPhase, ToolPermissionState,
    ToolPermissionStreamId, WithdrawToolPermission,
};
use trogon_team_service::TeamServiceError;

use super::actor::{actor_headers, recorded_actor};
use super::config::ToolPermissionStoreConfig;
use super::store::ToolPermissionJetStreamStore;

/// Durable, tenant-scoped tool-permission histories for managed Team turns.
#[derive(Clone)]
pub struct SessionToolPermissions {
    store: ToolPermissionJetStreamStore,
}

impl SessionToolPermissions {
    /// Opens (or validates) the protected tool-permission history for `tenant`.
    pub async fn open(js: jetstream::Context, tenant: &str, capacity: NonZeroU32) -> Result<Self, TeamServiceError> {
        let config = ToolPermissionStoreConfig::new(tenant, capacity)?;
        Ok(Self {
            store: ToolPermissionJetStreamStore::open(js, &config).await?,
        })
    }

    /// Replays protected history for one permission stream. Missing histories are empty.
    pub async fn read(&self, stream: &ToolPermissionStreamId) -> Result<ToolPermissionState, TeamServiceError> {
        self.require_tenant(stream)?;
        self.load(stream).await
    }

    /// Opens an exact tool-call permission request. Exact retries are idempotent.
    pub async fn request(
        &self,
        command: &RequestToolPermission,
        principal: &CommandPrincipal,
    ) -> Result<ToolPermissionState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_agent(principal, command.stream_id().scope().agent_id.as_str())?;
        self.execute(command, principal, |phase| {
            matches!(
                phase,
                ToolPermissionPhase::Pending { requested_at, expires_at }
                | ToolPermissionPhase::Approved { requested_at, expires_at, .. }
                | ToolPermissionPhase::Denied { requested_at, expires_at, .. }
                | ToolPermissionPhase::Withdrawn { requested_at, expires_at, .. }
                | ToolPermissionPhase::Consumed { requested_at, expires_at, .. }
                if *requested_at == command.now() && *expires_at == command.expires_at()
            )
        })
        .await
    }

    /// Records an authorized Person approve-once or deny. Exact retries are idempotent.
    pub async fn decide(
        &self,
        command: &DecideToolPermission,
        principal: &CommandPrincipal,
    ) -> Result<ToolPermissionState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_person(principal, command.person_id().as_str())?;
        self.execute(command, principal, |phase| {
            matches!(
                (phase, command.decision()),
                (
                    ToolPermissionPhase::Approved { person_id, .. },
                    ToolPermissionDecision::ApproveOnce
                ) | (ToolPermissionPhase::Denied { person_id, .. }, ToolPermissionDecision::Deny)
                    if person_id == command.person_id()
            )
        })
        .await
    }

    /// Withdraws a pending or unused approval after attachment loss. Exact retries are idempotent.
    pub async fn withdraw(
        &self,
        command: &WithdrawToolPermission,
        principal: &CommandPrincipal,
    ) -> Result<ToolPermissionState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_agent(principal, command.stream_id().scope().agent_id.as_str())?;
        self.execute(command, principal, |phase| {
            matches!(phase, ToolPermissionPhase::Withdrawn { .. })
        })
        .await
    }

    /// Consumes one unused approve-once decision.
    ///
    /// Concurrent consumes deliver success for exactly one winner. Exact retries of a
    /// prior consume never return success; callers that need the durable outcome must
    /// [`read`](Self::read) the stream.
    pub async fn consume(
        &self,
        command: &ConsumeToolPermission,
        principal: &CommandPrincipal,
    ) -> Result<ToolPermissionState, TeamServiceError> {
        self.require_tenant(command.stream_id())?;
        require_agent(principal, command.stream_id().scope().agent_id.as_str())?;
        // Validate subject history against the full ToolPermissionStreamId before deciding.
        let stream = command.stream_id().clone();
        let (_, position) = self.authenticated_history(&stream).await?;
        let headers = actor_headers(principal).map_err(|_| TeamServiceError::InvalidInput)?;
        match CommandExecution::new(&self.store, command)
            .with_expected_revision(position)
            .with_principal(principal.clone())
            .with_headers(headers)
            .with_replay_limit(ReplayLimit::new(TOOL_PERMISSION_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => {
                self.store.check_history().await?;
                Ok(result.state)
            }
            // A prior consume must not authorize another call via Idempotent → Ok.
            Err(CommandError::Decide(ToolPermissionError::Idempotent)) => Err(TeamServiceError::Conflict),
            Err(CommandError::Decide(error)) => Err(map_decide(error)),
            Err(CommandError::Append(source)) => {
                // Race losers stay Conflict even when the durable phase already matches.
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict {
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

    async fn execute<C>(
        &self,
        command: &C,
        principal: &CommandPrincipal,
        committed: impl FnOnce(&ToolPermissionPhase) -> bool + Send,
    ) -> Result<ToolPermissionState, TeamServiceError>
    where
        C: Decider<
                StreamId = ToolPermissionStreamId,
                State = ToolPermissionState,
                Event = ToolPermissionEvent,
                DecideError = ToolPermissionError,
            > + Sync,
    {
        let stream = command.stream_id().clone();
        // Validate subject history against the full ToolPermissionStreamId before deciding.
        // Subject tokens are project/team/digest only; scope equality is pinned here.
        let (_, position) = self.authenticated_history(&stream).await?;
        let headers = actor_headers(principal).map_err(|_| TeamServiceError::InvalidInput)?;
        match CommandExecution::new(&self.store, command)
            .with_expected_revision(position)
            .with_principal(principal.clone())
            .with_headers(headers)
            .with_replay_limit(ReplayLimit::new(TOOL_PERMISSION_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => {
                self.store.check_history().await?;
                Ok(result.state)
            }
            Err(CommandError::Decide(ToolPermissionError::Idempotent)) => self.load(&stream).await,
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

    async fn load(&self, stream: &ToolPermissionStreamId) -> Result<ToolPermissionState, TeamServiceError> {
        self.authenticated_history(stream).await.map(|(state, _)| state)
    }

    async fn authenticated_history(
        &self,
        stream: &ToolPermissionStreamId,
    ) -> Result<(ToolPermissionState, Option<StreamPosition>), TeamServiceError> {
        self.store.check_history().await?;
        let max = TOOL_PERMISSION_HISTORY_LIMIT.get();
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
                .decode::<ToolPermissionEvent>()
                .map_err(|_| TeamServiceError::InvalidHistory)?
                .into_decoded()
                .ok_or(TeamServiceError::InvalidHistory)?;
            require_recorded_actor(&event, &decoded)?;
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(TeamServiceError::InvalidHistory);
        }
        // Pin full scope equality; subject tokens alone are not authority.
        let state = ToolPermissionState::replay(stream, &decoded_events).map_err(map_replay)?;
        self.store.check_history().await?;
        Ok((state, previous))
    }

    fn require_tenant(&self, stream: &ToolPermissionStreamId) -> Result<(), TeamServiceError> {
        if stream.scope().tenant_id != self.store.tenant() {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }
}

fn require_agent(principal: &CommandPrincipal, agent_id: &str) -> Result<(), TeamServiceError> {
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

fn require_recorded_actor(record: &StreamEvent, event: &ToolPermissionEvent) -> Result<(), TeamServiceError> {
    let actor = recorded_actor(record).map_err(|_| TeamServiceError::InvalidHistory)?;
    match event {
        ToolPermissionEvent::Requested(requested) => require_persisted_agent(&actor, requested.scope.agent_id.as_str()),
        ToolPermissionEvent::Withdrawn(withdrawn) => require_persisted_agent(&actor, withdrawn.scope.agent_id.as_str()),
        ToolPermissionEvent::Consumed(consumed) => require_persisted_agent(&actor, consumed.scope.agent_id.as_str()),
        ToolPermissionEvent::Decided(decided) => require_persisted_person(&actor, decided.person_id.as_str()),
    }
}

fn require_persisted_agent(actor: &SubjectPrincipal, agent_id: &str) -> Result<(), TeamServiceError> {
    if actor.kind() != PrincipalKind::Agent || actor.principal_id().as_str() != agent_id {
        return Err(TeamServiceError::InvalidHistory);
    }
    Ok(())
}

fn require_persisted_person(actor: &SubjectPrincipal, person_id: &str) -> Result<(), TeamServiceError> {
    if actor.kind() != PrincipalKind::Person || actor.principal_id().as_str() != person_id {
        return Err(TeamServiceError::InvalidHistory);
    }
    Ok(())
}

fn map_decide(error: ToolPermissionError) -> TeamServiceError {
    match error {
        ToolPermissionError::Idempotent => TeamServiceError::Conflict,
        ToolPermissionError::StaleRevision
        | ToolPermissionError::Conflict
        | ToolPermissionError::AlreadyRequested
        | ToolPermissionError::NotApproved => TeamServiceError::Conflict,
        ToolPermissionError::MissingPermission => TeamServiceError::NotFound,
        ToolPermissionError::UnauthorizedPerson
        | ToolPermissionError::WrongCaller
        | ToolPermissionError::WrongAttachment
        | ToolPermissionError::WrongAgent => TeamServiceError::Denied,
        ToolPermissionError::WrongStream | ToolPermissionError::MissingEvent | ToolPermissionError::InvalidSnapshot => {
            TeamServiceError::InvalidHistory
        }
        ToolPermissionError::HistoryLimit => TeamServiceError::HistoryLimit,
        ToolPermissionError::InvalidScope
        | ToolPermissionError::InvalidId
        | ToolPermissionError::InvalidExpiry
        | ToolPermissionError::InvalidRevision
        | ToolPermissionError::Expired
        | ToolPermissionError::AlreadyTerminal => TeamServiceError::InvalidInput,
    }
}

fn map_replay(error: ToolPermissionError) -> TeamServiceError {
    match error {
        ToolPermissionError::WrongStream
        | ToolPermissionError::MissingEvent
        | ToolPermissionError::InvalidSnapshot
        | ToolPermissionError::InvalidRevision
        | ToolPermissionError::AlreadyRequested
        | ToolPermissionError::AlreadyTerminal
        | ToolPermissionError::Expired
        | ToolPermissionError::InvalidExpiry
        | ToolPermissionError::NotApproved => TeamServiceError::InvalidHistory,
        ToolPermissionError::HistoryLimit => TeamServiceError::HistoryLimit,
        other => map_decide(other),
    }
}
