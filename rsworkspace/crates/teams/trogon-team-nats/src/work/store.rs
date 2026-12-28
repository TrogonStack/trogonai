use async_nats::jetstream;
use futures::StreamExt as _;
use trogon_decider_nats::{JetStreamStore, JetStreamStoreError, ensure_bucket, ensure_stream};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};
use trogon_team::{TaskId, WorkScope, WorkStreamId};
use trogonai_proto::teams::TenantId;

use super::{
    WorkStoreConfig, WorkStoreError, WorkSubjectError,
    profile::{validate_history, validate_snapshots},
};

/// Work reads replay protected history. Snapshots never authorize claims.
#[derive(Clone)]
pub struct WorkJetStreamStore {
    inner: JetStreamStore<super::subjects::WorkSubjects>,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkListError {
    #[error("cannot inspect work subjects")]
    StreamInfo(#[from] jetstream::stream::InfoError),
    #[error("work event history no longer satisfies the required storage profile")]
    UnsafeHistory(#[source] Box<WorkStoreError>),
    #[error("work list subject is invalid")]
    Subject,
    #[error("work list scope is invalid")]
    InvalidScope,
    #[error("work listing exceeds the caller bound")]
    Overflow,
    #[error("work history exceeds the replay limit")]
    HistoryLimit,
    #[error("work history is invalid")]
    InvalidHistory,
    #[error("work store is unavailable")]
    Unavailable,
}

impl WorkJetStreamStore {
    pub async fn open(context: jetstream::Context, config: &WorkStoreConfig) -> Result<Self, WorkStoreError> {
        let required = config.stream_config();
        let events = ensure_stream(&context, required.clone()).await?;
        validate_history(&required, &events.cached_info().config)?;
        let bucket = config.snapshot_config();
        let snapshots = ensure_bucket(&context, bucket.clone()).await?;
        validate_snapshots(&bucket, &snapshots.stream.cached_info().config)?;
        Ok(Self {
            inner: JetStreamStore::builder(context, events, snapshots).with_subject_resolver(config.subjects.clone()),
        })
    }

    pub fn tenant(&self) -> &TenantId {
        &self.inner.subject_resolver().tenant
    }

    /// Enumerates task IDs under one project/team subject filter.
    ///
    /// Fails closed when more subjects exist than `max_tasks`. Returned IDs are sorted.
    pub(crate) async fn list_tasks(
        &self,
        project: &str,
        team: &str,
        max_tasks: usize,
    ) -> Result<Vec<String>, WorkListError> {
        WorkScope::new(
            self.tenant().value.as_str(),
            project,
            team,
            TaskId::new("task").map_err(|_| WorkListError::InvalidScope)?,
        )
        .map_err(|_| WorkListError::InvalidScope)?;
        let events = self.inner.events_stream();
        let current = events.get_info().await?;
        validate_history(&events.cached_info().config, &current.config)
            .map_err(|error| WorkListError::UnsafeHistory(Box::new(error)))?;
        let filter = self.inner.subject_resolver().team_filter(project, team);
        let mut subjects = events.info_with_subjects(filter).await?;
        let mut tasks = Vec::new();
        while let Some(entry) = subjects.next().await {
            let (subject, _) = entry?;
            if tasks.len() >= max_tasks {
                return Err(WorkListError::Overflow);
            }
            let task = self
                .inner
                .subject_resolver()
                .task_from_subject(&subject, project, team)
                .map_err(|_| WorkListError::Subject)?;
            tasks.push(task);
        }
        tasks.sort();
        Ok(tasks)
    }
}

impl StreamRead<WorkStreamId> for WorkJetStreamStore {
    type Error = JetStreamStoreError<WorkSubjectError>;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, WorkStreamId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, WorkStreamId>,
        max: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.inner.read_stream_bounded(request, max).await
    }
}

impl StreamAppend<WorkStreamId> for WorkJetStreamStore {
    type Error = JetStreamStoreError<WorkSubjectError>;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, WorkStreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
