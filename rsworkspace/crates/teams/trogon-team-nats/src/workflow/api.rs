use trogon_decider_runtime::{
    AppendFailure, CommandError, CommandExecution, Decider, Headers, ReadFrom, ReadStreamRequest, ReplayLimit,
    StreamAppend, StreamRead, read_stream_for_execution,
};
use trogon_team::{
    CancelJob, OpenJob, SubmitReview, SubmitStepResult, WORKFLOW_HISTORY_LIMIT, WorkflowError, WorkflowEvent,
    WorkflowPhase, WorkflowSnapshot, WorkflowState, WorkflowStreamId,
};

/// Host-facing view of one workflow stream after a command or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowView {
    pub stream: WorkflowStreamId,
    pub snapshot: WorkflowSnapshot,
}

impl WorkflowView {
    pub fn revision(&self) -> Option<u64> {
        self.snapshot.revision
    }

    pub fn phase(&self) -> &WorkflowPhase {
        &self.snapshot.phase
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WorkflowDispatchError {
    #[error(transparent)]
    Decide(#[from] WorkflowError),
    #[error("workflow changed since the supplied revision")]
    Conflict,
    #[error("workflow history exceeds the replay limit")]
    HistoryLimit,
    #[error("workflow history is invalid")]
    InvalidHistory,
    #[error("workflow store is unavailable")]
    Unavailable,
}

/// Trusted-host API over a Decider-backed workflow store.
#[derive(Clone)]
pub struct WorkflowApi<S> {
    store: S,
    headers: Headers,
}

impl<S> WorkflowApi<S> {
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

impl<S> WorkflowApi<S>
where
    S: StreamRead<WorkflowStreamId> + StreamAppend<WorkflowStreamId>,
{
    pub async fn open(&self, command: OpenJob) -> Result<WorkflowView, WorkflowDispatchError> {
        self.execute(&command).await
    }

    pub async fn submit_result(&self, command: SubmitStepResult) -> Result<WorkflowView, WorkflowDispatchError> {
        self.execute(&command).await
    }

    pub async fn submit_review(&self, command: SubmitReview) -> Result<WorkflowView, WorkflowDispatchError> {
        self.execute(&command).await
    }

    pub async fn cancel(&self, command: CancelJob) -> Result<WorkflowView, WorkflowDispatchError> {
        self.execute(&command).await
    }

    pub async fn get(&self, stream: &WorkflowStreamId) -> Result<WorkflowView, WorkflowDispatchError> {
        let max = WORKFLOW_HISTORY_LIMIT.get();
        let read = read_stream_for_execution(
            &self.store,
            ReadStreamRequest {
                stream_id: stream,
                from: ReadFrom::Beginning,
            },
            Some(max + 1),
        )
        .await
        .map_err(|_| WorkflowDispatchError::Unavailable)?;
        if read.events.len() as u64 > max {
            return Err(WorkflowDispatchError::HistoryLimit);
        }
        let mut previous = None;
        let mut decoded_events = Vec::with_capacity(read.events.len());
        for event in read.events {
            if event.stream_id() != stream.as_ref() || previous.is_some_and(|p| p >= event.stream_position) {
                return Err(WorkflowDispatchError::InvalidHistory);
            }
            previous = Some(event.stream_position);
            let decoded = event
                .decode::<WorkflowEvent>()
                .map_err(|_| WorkflowDispatchError::InvalidHistory)?
                .into_decoded()
                .ok_or(WorkflowDispatchError::InvalidHistory)?;
            decoded_events.push(decoded);
        }
        if previous != read.current_position {
            return Err(WorkflowDispatchError::InvalidHistory);
        }
        if previous.is_none() {
            return Err(WorkflowError::MissingJob.into());
        }
        // Reject cross-scope or otherwise untrusted history before returning a snapshot.
        let state = WorkflowState::replay(stream, &decoded_events).map_err(|error| match error {
            WorkflowError::WrongStream | WorkflowError::InvalidRevision | WorkflowError::InvalidSnapshot => {
                WorkflowDispatchError::InvalidHistory
            }
            WorkflowError::HistoryLimit => WorkflowDispatchError::HistoryLimit,
            other => WorkflowDispatchError::Decide(other),
        })?;
        Ok(WorkflowView {
            stream: stream.clone(),
            snapshot: state.snapshot().clone(),
        })
    }

    async fn execute<C>(&self, command: &C) -> Result<WorkflowView, WorkflowDispatchError>
    where
        C: Decider<
                StreamId = WorkflowStreamId,
                State = WorkflowState,
                Event = WorkflowEvent,
                DecideError = WorkflowError,
            > + Sync,
    {
        let stream = command.stream_id().clone();
        match CommandExecution::new(&self.store, command)
            .with_headers(self.headers.clone())
            .with_replay_limit(ReplayLimit::new(WORKFLOW_HISTORY_LIMIT))
            .execute()
            .await
        {
            Ok(result) => Ok(WorkflowView {
                stream,
                snapshot: result.state.snapshot().clone(),
            }),
            Err(CommandError::Decide(WorkflowError::Idempotent)) => self.get(&stream).await,
            Err(CommandError::PreconditionConflict(_)) => Err(WorkflowDispatchError::Conflict),
            Err(CommandError::Decide(error)) => Err(WorkflowDispatchError::Decide(error)),
            Err(CommandError::Append(source))
                if self.store.classify_append_failure(&source) == AppendFailure::WriteConflict =>
            {
                Err(WorkflowDispatchError::Conflict)
            }
            Err(CommandError::ReadStream(_)) | Err(CommandError::Append(_)) | Err(CommandError::Overloaded(_)) => {
                Err(WorkflowDispatchError::Unavailable)
            }
            Err(CommandError::ReplayLimitExceeded(_)) => Err(WorkflowDispatchError::HistoryLimit),
            Err(_) => Err(WorkflowDispatchError::InvalidHistory),
        }
    }
}
