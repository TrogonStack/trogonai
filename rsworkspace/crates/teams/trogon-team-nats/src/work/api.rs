use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, Decider, Headers, ReadFrom, ReadStreamRequest, ReplayLimit,
    StreamAppend, StreamRead, read_stream_for_execution,
};
use trogon_team::{
    CancelWork, ClaimWork, CompleteWork, FencingToken, OfferWork, RenewWork, WORK_HISTORY_LIMIT, WorkError, WorkEvent,
    WorkPhase, WorkSnapshot, WorkState, WorkStreamId,
};

/// Host-facing view of one work stream after a command or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkView {
    pub stream: WorkStreamId,
    pub snapshot: WorkSnapshot,
}

impl WorkView {
    pub fn revision(&self) -> Option<u64> {
        self.snapshot.revision
    }

    pub fn fencing_token(&self) -> Option<FencingToken> {
        match &self.snapshot.phase {
            WorkPhase::Claimed { fencing_token, .. } | WorkPhase::Completed { fencing_token, .. } => {
                Some(*fencing_token)
            }
            WorkPhase::Cancelled {
                fencing_token: Some(token),
                ..
            } => Some(*token),
            WorkPhase::Missing
            | WorkPhase::Offered { .. }
            | WorkPhase::Cancelled {
                fencing_token: None, ..
            } => None,
        }
    }

    pub fn phase(&self) -> &WorkPhase {
        &self.snapshot.phase
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorkDispatchError {
    #[error(transparent)]
    Decide(#[from] WorkError),
    #[error("work changed since the supplied revision")]
    Conflict,
    #[error("work history exceeds the replay limit")]
    HistoryLimit,
    #[error("work history is invalid")]
    InvalidHistory,
    #[error("work store is unavailable")]
    Unavailable,
}

/// Trusted-host API over a Decider-backed work store.
#[derive(Clone)]
pub struct WorkApi<S> {
    store: S,
    headers: Headers,
}

impl<S> WorkApi<S> {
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

impl<S> WorkApi<S>
where
    S: StreamRead<WorkStreamId> + StreamAppend<WorkStreamId>,
{
    pub async fn offer(&self, command: OfferWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn claim(&self, command: ClaimWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn renew(&self, command: RenewWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn complete(&self, command: CompleteWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn cancel(&self, command: CancelWork) -> Result<WorkView, WorkDispatchError> {
        self.execute(&command).await
    }

    pub async fn get(&self, stream: &WorkStreamId) -> Result<WorkView, WorkDispatchError> {
        let max = WORK_HISTORY_LIMIT.get();
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(max + 1),
        )
        .await
        .map_err(|_| WorkDispatchError::Unavailable)?;
        if read.events.len() as u64 > max {
            return Err(WorkDispatchError::HistoryLimit);
        }
        let mut previous = None;
        let mut decoded_events = Vec::with_capacity(read.events.len());
        for event in read.events {
            if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(WorkDispatchError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<WorkEvent>()
                .map_err(|_| WorkDispatchError::InvalidHistory)?
                .into_decoded()
                .ok_or(WorkDispatchError::InvalidHistory)?;
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(WorkDispatchError::InvalidHistory);
        }
        if previous.is_none() {
            return Err(WorkError::MissingWork.into());
        }
        // Reject cross-scope or otherwise untrusted history before returning a snapshot.
        let state = WorkState::replay(stream, &decoded_events).map_err(|error| match error {
            WorkError::WrongStream | WorkError::InvalidRevision | WorkError::InvalidSnapshot => {
                WorkDispatchError::InvalidHistory
            }
            WorkError::HistoryLimit => WorkDispatchError::HistoryLimit,
            other => WorkDispatchError::Decide(other),
        })?;
        Ok(WorkView {
            stream: stream.clone(),
            snapshot: state.snapshot().clone(),
        })
    }

    async fn execute<C>(&self, command: &C) -> Result<WorkView, WorkDispatchError>
    where
        C: Decider<StreamId = WorkStreamId, State = WorkState, Event = WorkEvent, DecideError = WorkError> + Sync,
    {
        let stream = command.stream_id().clone();
        match CommandExecution::new(&self.store, command)
            .with_headers(self.headers.clone())
            .with_replay_limit(ReplayLimit::new(WORK_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(WorkView {
                stream,
                snapshot: result.state.snapshot().clone(),
            }),
            Err(CommandError::Decide(WorkError::Idempotent)) => self.get(&stream).await,
            Err(CommandError::PreconditionConflict(_)) => Err(WorkDispatchError::Conflict),
            Err(CommandError::Decide(error)) => Err(WorkDispatchError::Decide(error)),
            Err(CommandError::Append(source))
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
            {
                // A concurrent writer won. Retrying the same offer or result yields Idempotent.
                Err(WorkDispatchError::Conflict)
            }
            Err(CommandError::ReadStream(_)) | Err(CommandError::Append(_)) | Err(CommandError::Overloaded(_)) => {
                Err(WorkDispatchError::Unavailable)
            }
            Err(CommandError::ReplayLimitExceeded(_)) => Err(WorkDispatchError::HistoryLimit),
            Err(_) => Err(WorkDispatchError::InvalidHistory),
        }
    }
}
