//! The worker and the sweeper can both read the stream at the same position and
//! decide against it. The `StreamUnchanged` precondition lets only the first
//! append land, so an attempt can never be both stored and abandoned.
//!
//! [`StaleRead`] reproduces that interleaving: the losing side decides against
//! a copy of the stream frozen at the shared read position, while its append
//! goes to the live stream the winner already moved.

use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution, DecisionError,
    InMemoryStore, ReadStreamRequest, ReadStreamResponse, StoreError, StreamAppend, StreamAppendError, StreamRead,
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
    CommandExecution::new(&store, &import_file("board:thread-1", "connection-a"))
        .execute()
        .await
        .unwrap();
    CommandExecution::new(&store, &start()).execute().await.unwrap();
    store
}

#[tokio::test]
async fn sweeper_deciding_on_the_workers_read_position_conflicts() {
    let live = started_import().await;
    let frozen = started_import().await;

    CommandExecution::new(&live, &record_stored(1)).execute().await.unwrap();

    let stale = StaleRead {
        frozen: &frozen,
        live: &live,
    };
    let error = CommandExecution::new(&stale, &abandon_after_deadline())
        .execute()
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            CommandError::Store(StoreError::Append(StreamAppendError::WriteConflict { .. }))
        ),
        "unexpected error: {error:?}"
    );

    let error = CommandExecution::new(&live, &abandon_after_deadline())
        .execute()
        .await
        .unwrap_err();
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

    CommandExecution::new(&live, &abandon_after_deadline())
        .execute()
        .await
        .unwrap();

    let stale = StaleRead {
        frozen: &frozen,
        live: &live,
    };
    let error = CommandExecution::new(&stale, &record_stored(1))
        .execute()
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
    CommandExecution::new(&store, &import_file("board:thread-1", "connection-a"))
        .execute()
        .await
        .unwrap();
    let observed = CommandExecution::new(&store, &start())
        .execute()
        .await
        .unwrap()
        .stream_position();
    CommandExecution::new(&store, &import_file("board:thread-2", "connection-a"))
        .execute()
        .await
        .unwrap();

    let error = CommandExecution::new(&store, &record_stored(1))
        .with_expected_revision(observed)
        .execute()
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
