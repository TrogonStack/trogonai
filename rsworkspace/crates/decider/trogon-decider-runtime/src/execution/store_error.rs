/// The storage operation that failed during command execution.
#[derive(Debug, thiserror::Error)]
pub enum StoreError<ReadSnapshotError, ReadStreamError, AppendStreamError> {
    /// The runtime could not load the snapshot.
    #[error("command snapshot read failed: {0}")]
    ReadSnapshot(#[source] ReadSnapshotError),
    /// The runtime could not read a chunk of history.
    #[error("command stream read failed: {0}")]
    ReadStream(#[source] ReadStreamError),
    /// The store failed to append the decided batch.
    #[error("command stream append failed: {0}")]
    Append(#[source] AppendStreamError),
}
