use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, Decider, Headers, ReadFrom, ReadStreamRequest, ReplayLimit,
    StreamAppend, StreamRead, read_stream_for_execution,
};
use trogon_team::{
    GrantOperatorRole, PublishRoleCeiling, ROLE_POLICY_HISTORY_LIMIT, ReduceOperatorRole, RevokeOperatorRole,
    RevokeRoleCeiling, RolePolicyError, RolePolicyEvent, RolePolicyPhase, RolePolicySnapshot, RolePolicyState,
    RolePolicyStreamId,
};

/// Host-facing view of one role-policy stream after a command or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolePolicyView {
    pub stream: RolePolicyStreamId,
    pub snapshot: RolePolicySnapshot,
}

impl RolePolicyView {
    pub fn revision(&self) -> Option<u64> {
        self.snapshot.revision
    }

    pub fn phase(&self) -> &RolePolicyPhase {
        &self.snapshot.phase
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RolePolicyDispatchError {
    #[error(transparent)]
    Decide(#[from] RolePolicyError),
    #[error("role-policy changed since the supplied revision")]
    Conflict,
    #[error("role-policy history exceeds the replay limit")]
    HistoryLimit,
    #[error("role-policy history is invalid")]
    InvalidHistory,
    #[error("role-policy store is unavailable")]
    Unavailable,
}

/// Trusted-host API over a Decider-backed role-policy store.
///
/// Callers must already authorize the issuer or operator. This API only
/// persists typed events against exact Agent-revision streams.
#[derive(Clone)]
pub struct RolePolicyApi<S> {
    store: S,
    headers: Headers,
}

impl<S> RolePolicyApi<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            headers: Headers::empty(),
        }
    }

    /// Bind trusted event metadata to this request only.
    pub fn with_headers(mut self, headers: Headers) -> Self {
        self.headers = headers;
        self
    }

    pub fn store(&self) -> &S {
        &self.store
    }
}

impl<S> RolePolicyApi<S>
where
    S: StreamRead<RolePolicyStreamId> + StreamAppend<RolePolicyStreamId>,
{
    pub async fn publish(&self, command: PublishRoleCeiling) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.execute(&command).await
    }

    pub async fn grant(&self, command: GrantOperatorRole) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.execute(&command).await
    }

    pub async fn reduce(&self, command: ReduceOperatorRole) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.execute(&command).await
    }

    pub async fn revoke_grant(&self, command: RevokeOperatorRole) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.execute(&command).await
    }

    pub async fn revoke_ceiling(&self, command: RevokeRoleCeiling) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.execute(&command).await
    }

    /// Recheck the history and both deadlines before using an operator grant.
    /// Agent skills, current membership and Session authority still require separate checks.
    pub async fn active_grant(
        &self,
        stream: &RolePolicyStreamId,
        now: trogon_team::UnixMillis,
    ) -> Result<Option<trogon_team::OperatorRoleGrant>, RolePolicyDispatchError> {
        let (view, _) = self.load(stream).await?;
        match view.snapshot.phase {
            RolePolicyPhase::Bound {
                ceiling,
                grant: Some(grant),
            } if now < ceiling.expires_at && now < grant.expires_at => Ok(Some(grant)),
            _ => Ok(None),
        }
    }

    /// Return the latest audit facts, including expired grants.
    pub async fn get(&self, stream: &RolePolicyStreamId) -> Result<RolePolicyView, RolePolicyDispatchError> {
        self.load(stream).await.map(|(view, _)| view)
    }

    /// Return a complete validated history for one authorized scope.
    /// Never expose a prefix when a later event fails validation.
    pub async fn history(&self, stream: &RolePolicyStreamId) -> Result<Vec<RolePolicyEvent>, RolePolicyDispatchError> {
        self.load(stream).await.map(|(_, events)| events)
    }

    async fn load(
        &self,
        stream: &RolePolicyStreamId,
    ) -> Result<(RolePolicyView, Vec<RolePolicyEvent>), RolePolicyDispatchError> {
        let max = ROLE_POLICY_HISTORY_LIMIT.get();
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(max + 1),
        )
        .await
        .map_err(|_| RolePolicyDispatchError::Unavailable)?;
        if read.events.len() as u64 > max {
            return Err(RolePolicyDispatchError::HistoryLimit);
        }
        let mut previous = None;
        let mut decoded_events = Vec::with_capacity(read.events.len());
        for event in read.events {
            if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(RolePolicyDispatchError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<RolePolicyEvent>()
                .map_err(|_| RolePolicyDispatchError::InvalidHistory)?
                .into_decoded()
                .ok_or(RolePolicyDispatchError::InvalidHistory)?;
            // Subject tokens alone are not authority; pin full scope equality.
            if decoded.scope() != stream.scope() {
                return Err(RolePolicyDispatchError::InvalidHistory);
            }
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(RolePolicyDispatchError::InvalidHistory);
        }
        let state = RolePolicyState::replay(stream, &decoded_events).map_err(map_replay)?;
        let view = RolePolicyView {
            stream: stream.clone(),
            snapshot: state.snapshot().clone(),
        };
        Ok((view, decoded_events))
    }

    async fn execute<C>(&self, command: &C) -> Result<RolePolicyView, RolePolicyDispatchError>
    where
        C: Decider<
                StreamId = RolePolicyStreamId,
                State = RolePolicyState,
                Event = RolePolicyEvent,
                DecideError = RolePolicyError,
            > + Sync,
    {
        let stream = command.stream_id().clone();
        // Validate subject history against the full RolePolicyStreamId before deciding.
        self.load(&stream).await?;
        match CommandExecution::new(&self.store, command)
            .with_headers(self.headers.clone())
            .with_replay_limit(ReplayLimit::new(ROLE_POLICY_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(RolePolicyView {
                stream,
                snapshot: result.state.snapshot().clone(),
            }),
            Err(CommandError::PreconditionConflict(_)) => Err(RolePolicyDispatchError::Conflict),
            Err(CommandError::Decide(error)) => Err(RolePolicyDispatchError::Decide(error)),
            Err(CommandError::Append(source))
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
            {
                Err(RolePolicyDispatchError::Conflict)
            }
            Err(CommandError::ReadStream(_)) | Err(CommandError::Append(_)) | Err(CommandError::Overloaded(_)) => {
                Err(RolePolicyDispatchError::Unavailable)
            }
            Err(CommandError::ReplayLimitExceeded(_)) => Err(RolePolicyDispatchError::HistoryLimit),
            Err(_) => Err(RolePolicyDispatchError::InvalidHistory),
        }
    }
}

fn map_replay(error: RolePolicyError) -> RolePolicyDispatchError {
    match error {
        RolePolicyError::HistoryLimit => RolePolicyDispatchError::HistoryLimit,
        _ => RolePolicyDispatchError::InvalidHistory,
    }
}
