//! The worker and the sweeper can both read the stream at the same position and
//! decide against it. The `StreamUnchanged` precondition lets only the first
//! append land, so an attempt can never be both stored and abandoned.
//!
//! [`StaleRead`] reproduces that interleaving: the losing side decides against
//! a copy of the stream frozen at the shared read position, while its append
//! goes to the live stream the winner already moved.

use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandError, DeciderRuntime, DecisionError,
    InMemoryStore, Native, ReadStreamRequest, ReadStreamResponse, StoreError, StreamAppend, StreamAppendError,
    StreamRead,
};

use super::super::domain::AbandonmentCause;
use super::super::{AbandonFileImportAttempt, AbandonFileImportAttemptError, StartFileImportAttempt};
use super::{at, attempt, budget, file_import_id, import_file, record_stored};

/// Reads from `frozen` and appends to `live`.
struct StaleRead<'a> {
    frozen: &'a InMemoryStore,
    live: &'a InMemoryStore,
}

impl<StreamId> StreamRead<StreamId> for StaleRead<'_>
where
    StreamId: AsRef<str> + ToString + Send + Sync + ?Sized,
{
    type Error = std::convert::Infallible;

    async fn read_stream(&self, request: ReadStreamRequest<'_, StreamId>) -> Result<ReadStreamResponse, Self::Error> {
        self.frozen.read_stream(request).await
    }
}

impl<StreamId> StreamAppend<StreamId> for StaleRead<'_>
where
    StreamId: AsRef<str> + ToString + Send + Sync + ?Sized,
{
    type Error = StreamAppendError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, StreamId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.live.append_stream(request).await
    }

    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        StreamAppend::<StreamId>::classify_append_failure(self.live, error)
    }
}

fn start() -> StartFileImportAttempt {
    StartFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(1),
        started_at: at(0),
        delivery_budget: budget(),
    }
}

fn abandon_after_deadline() -> AbandonFileImportAttempt {
    AbandonFileImportAttempt {
        file_import_id: file_import_id(),
        attempt: attempt(1),
        observed_at: at(601),
        cause: AbandonmentCause::DeadlinePassed,
    }
}

/// A store holding a requested import whose first attempt started.
async fn started_import() -> InMemoryStore {
    let store = InMemoryStore::new();
    let runtime = DeciderRuntime::new(&store, Native);
    runtime
        .execute(&import_file("board:thread-1", "connection-a"))
        .await
        .unwrap();
    runtime.execute(&start()).await.unwrap();
    store
}

#[tokio::test]
async fn sweeper_deciding_on_the_workers_read_position_conflicts() {
    let live = started_import().await;
    let frozen = started_import().await;

    let runtime = DeciderRuntime::new(&live, Native);
    runtime.execute(&record_stored(1)).await.unwrap();

    let stale = StaleRead {
        frozen: &frozen,
        live: &live,
    };
    let error = DeciderRuntime::new(&stale, Native)
        .execute(&abandon_after_deadline())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
        ),
        "unexpected error: {error:?}"
    );

    let error = runtime.execute(&abandon_after_deadline()).await.unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Decision(DecisionError::Rejected(
                AbandonFileImportAttemptError::AttemptClosed { .. }
            ))
        ),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn worker_deciding_on_the_sweepers_read_position_conflicts() {
    let live = started_import().await;
    let frozen = started_import().await;

    DeciderRuntime::new(&live, Native)
        .execute(&abandon_after_deadline())
        .await
        .unwrap();

    let stale = StaleRead {
        frozen: &frozen,
        live: &live,
    };
    let error = DeciderRuntime::new(&stale, Native)
        .execute(&record_stored(1))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
        ),
        "unexpected error: {error:?}"
    );
}

#[tokio::test]
async fn caller_pinned_read_position_conflicts_after_the_stream_moved() {
    let store = InMemoryStore::new();
    let runtime = DeciderRuntime::new(&store, Native);
    runtime
        .execute(&import_file("board:thread-1", "connection-a"))
        .await
        .unwrap();
    let observed = runtime.execute(&start()).await.unwrap().stream_position;
    runtime
        .execute(&import_file("board:thread-2", "connection-a"))
        .await
        .unwrap();

    let error = runtime
        .execute(&record_stored(1))
        .with_expected_revision(observed)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
        ),
        "unexpected error: {error:?}"
    );
}
