//! Where task streams and the read model live.

use async_nats::jetstream::{self, kv, stream};
use trogon_decider_nats::{
    EnsureBucketError, EnsureStreamError, JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver,
    SubjectScope, SubjectScopeError, SubjectState, ensure_bucket, ensure_stream, subject_current_position,
};

use crate::commands::domain::TaskStreamId;
use crate::constants::{EVENTS_FILTER, EVENTS_STREAM, EVENTS_SUBJECT_ROOT, TASKS_BUCKET};

pub type EventStore = JetStreamStore<TaskSubjects>;

#[derive(Debug, Clone)]
pub struct TaskSubjects {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskSubjectError {
    #[error("task subject is invalid: {0}")]
    Subject(#[from] async_nats::subject::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<TaskStreamId> for TaskSubjects {
    type Error = TaskSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &stream::Stream,
        key: &TaskStreamId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(key.event_subject())?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    #[error(transparent)]
    Stream(#[from] EnsureStreamError),
    #[error(transparent)]
    Bucket(#[from] EnsureBucketError),
    #[error(transparent)]
    Scope(#[from] SubjectScopeError),
}

pub struct Topology {
    pub events: stream::Stream,
    pub tasks: kv::Store,
    pub store: EventStore,
}

/// Creates what is missing and checks what exists.
pub async fn provision(js: &jetstream::Context) -> Result<Topology, ProvisionError> {
    let events = ensure_stream(
        js,
        stream::Config {
            name: EVENTS_STREAM.to_owned(),
            subjects: vec![EVENTS_FILTER.to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            // Reads must see the leader's current position.
            allow_direct: false,
            mirror_direct: false,
            ..Default::default()
        },
    )
    .await?;
    let tasks = ensure_bucket(
        js,
        kv::Config {
            bucket: TASKS_BUCKET.to_owned(),
            history: 1,
            ..Default::default()
        },
    )
    .await?;
    // The read model seeds command replay, so the store's own snapshots are unused.
    let store =
        JetStreamStore::builder(js.clone(), events.clone(), tasks.clone()).with_subject_resolver(TaskSubjects {
            scope: SubjectScope::new(EVENTS_SUBJECT_ROOT)?,
        });
    Ok(Topology { events, tasks, store })
}
