use std::time::Duration;

use futures::{Stream, StreamExt};

use crate::DockerError;

/// The next item of a streamed response body, or `None` at its end, failing once `idle` passes without one.
///
/// bollard's client timeout ends when the response headers arrive, so without this a daemon that stalls mid-body
/// would hang the caller forever. Time the caller spends on an item does not count against `idle`.
pub async fn next_within_idle<S>(
    stream: &mut S,
    operation: &'static str,
    idle: Duration,
) -> Result<Option<S::Item>, DockerError>
where
    S: Stream + Unpin,
{
    tokio::time::timeout(idle, stream.next())
        .await
        .map_err(|_| DockerError::StreamStalled { operation, idle })
}
